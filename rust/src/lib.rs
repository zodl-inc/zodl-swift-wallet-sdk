#![deny(unsafe_op_in_unsafe_fn)]
#![recursion_limit = "256"]

use std::collections::{HashMap, HashSet};
use std::convert::{Infallible, TryFrom, TryInto};
use std::error::Error;
use std::ffi::{CStr, CString, OsStr};
use std::num::{NonZeroU32, NonZeroUsize};
use std::os::raw::c_char;
use std::os::unix::ffi::OsStrExt;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::slice;
use std::time::UNIX_EPOCH;
use std::{array::TryFromSliceError, time::SystemTime};

use anyhow::{Context, anyhow};
use bitflags::bitflags;
use ffi_helpers::panic::catch_panic;
use http_body_util::BodyExt;
use nonempty::NonEmpty;
use pczt::{
    Pczt,
    roles::{combiner::Combiner, prover::Prover},
};
use prost::Message;
use secrecy::{ExposeSecret, Secret};
use tor_rtcompat::ToplevelBlockOn as _;
use tracing::{debug, metadata::LevelFilter};
use tracing_subscriber::prelude::*;
use uuid::Uuid;

use transparent::{
    address::TransparentAddress,
    bundle::{OutPoint, TxOut},
};
use zcash_address::ZcashAddress;
use zcash_client_backend::{
    address::{Address, TransparentReceiver},
    data_api::{
        Account, AccountBirthday, AccountPurpose, AccountSource, CoinbaseFilter, InputSource,
        MaxSpendMode, SeedRelevance, TransactionDataRequest, TransactionExpiry, TransactionStatus,
        TransparentBalances, TransparentKeyOrigin, WalletCommitmentTrees, WalletRead,
        WalletSummary, WalletWrite, Zip32Derivation,
        anchor_retention::{AnchorRetention, AnchorRetentionInterval},
        chain::{CommitmentTreeRoot, scan_cached_blocks},
        error::Error as WalletError,
        scanning::ScanPriority,
        wallet::{
            self, SignerView, SpendPurpose, create_pczt_from_proposal,
            create_proposed_transactions, decrypt_and_store_transaction,
            extract_and_store_transaction_from_pczt,
            input_selection::{GreedyInputSelector, LockFilter, LockedInputPolicy},
            propose_send_max_transfer, propose_shielding, redact_pczt_for_signer,
        },
    },
    encoding::AddressCodec,
    fees::{
        DustOutputPolicy, SplitPolicy, StandardFeeRule, canonical_crossing_fee,
        zip317::MultiOutputChangeStrategy,
    },
    keys::{
        DecodingError, Era, ReceiverRequirement, ReceiverRequirementError, UnifiedAddressRequest,
        UnifiedFullViewingKey, UnifiedSpendingKey, transparent::TransparentKeyScope,
    },
    proposal::{MaxTransactionSize, ProposalError},
    proto::{proposal::Proposal, service::TreeState},
    tor::http::{HttpError, cryptex},
    wallet::{Exposure, NoteId, OvkPolicy, WalletTransparentOutput},
    zip321::TransactionRequest,
};
use zcash_client_sqlite::{
    AccountUuid, FsBlockDb, WalletDb,
    chain::{BlockMeta, init::init_blockmeta_db},
    error::SqliteClientError,
    util::SystemClock,
    wallet::init::WalletMigrationError,
};
use zcash_primitives::{
    block::BlockHash,
    merkle_tree::HashSer,
    transaction::builder::BundlePadding,
    transaction::{Transaction, TxId, TxVersion},
};
use zcash_proofs::prover::LocalTxProver;
use zcash_protocol::{
    ShieldedPool,
    consensus::{
        BlockHeight, BranchId, Network,
        Network::{MainNetwork, TestNetwork},
        NetworkType, NetworkUpgrade, Parameters,
    },
    local_consensus::LocalNetwork,
    memo::MemoBytes,
    value::{ZatBalance, Zatoshis},
};
use zcash_script::script;
use zip32::fingerprint::SeedFingerprint;

mod block_spacing;
mod custom_network;
/// cbindgen:ignore
#[cfg(target_vendor = "apple")]
mod darwin_qos;
mod derivation;
mod error_report;
mod ext_schema;
mod ffi;
// `liberated_payment.rs` is shared verbatim with the payment-minting tooling, so items this
// crate does not use (minting, link writing) are allowed rather than edited out, and rustfmt
// leaves it alone so the copies stay byte-identical. cbindgen must not parse it: its `Error` enum
// would shadow the generic `Error` paths cbindgen resolves elsewhere. `gift_ffi` carries its C
// surface, which presents a liberated payment to the SDK as a gift card.
/// cbindgen:ignore
#[allow(dead_code)]
#[rustfmt::skip]
mod liberated_payment;
mod gift_ffi;
mod interactive_qos;
mod ledger;
mod migration;
mod migration_engine;
mod migration_finalize;
mod migration_gate;
mod migration_keystone;
mod migration_plan_cache;
mod migration_turnstile;
mod ohttp;
mod ohttp_config;
mod ohttp_engine;
#[cfg(any(test, feature = "device-benchmarks"))]
mod ohttp_envelope_bench;
mod ohttp_health;
mod ohttp_hosts;
mod ohttp_pq;
mod ohttp_relay_sources;
mod ohttp_state_files;
mod ohttp_weights_v2;
mod payment_uri;
mod pczt_errors;
#[cfg(test)]
mod pczt_pq_tests;
mod pczt_txid;
#[cfg(test)]
mod pczt_validation_tests;
mod pool_selection;
mod pq_history;
mod pq_recipient;
mod pq_utxo;
mod quantum_safe;
mod retained_marks;
mod sapling_prover;
mod send_max;
mod single_use_address;
mod size_bound;
mod tor;
use tor::startup::*;
#[cfg(test)]
mod test_networks;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod transparent_balance_tests;
mod voting;
mod zip317;

#[cfg(target_vendor = "apple")]
mod os_log;

use crate::error_report::{ClassifiedError, ErrorKind};
use crate::migration_gate::{SubmissionRefusal, check_submittable};
use crate::pq_history::tor_reply;
use crate::tor::{TorRuntime, http::with_http_timeout};

fn unwrap_exc_or<T>(exc: Result<T, ()>, def: T) -> T {
    match exc {
        Ok(value) => value,
        Err(_) => def,
    }
}

fn unwrap_exc_or_null<T>(exc: Result<T, ()>) -> T
where
    T: ffi_helpers::Nullable,
{
    match exc {
        Ok(value) => value,
        Err(_) => ffi_helpers::Nullable::NULL,
    }
}

/// The anchor bucket interval used on every network other than production mainnet: 12 reference
/// blocks, so that a ZIP 318 pool migration passes through enough anchor boundaries to be
/// exercised end to end in a test run instead of over days of chain.
///
/// Shortening the grid also shortens the transfer and preparation delays, which the migration
/// backend derives from it, so this is the only value to choose.
const TEST_ANCHOR_RETENTION_INTERVAL: AnchorRetentionInterval =
    AnchorRetentionInterval::custom(NonZeroU32::new(12).expect("12 is nonzero"));

/// The grid on which a wallet on `network` retains note commitment tree checkpoints as durable
/// anchors, and correspondingly the grid its pool migrations anchor their transfers to.
///
/// Production mainnet gets the ZIP 318 interval, which every wallet on that network must share:
/// the anonymity set a boundary anchor provides is exactly the set of transfers that chose the same
/// boundary, so a wallet retaining a different grid than its peers is distinguishable from them.
/// Testnet and custom-parameter networks — which exist to exercise the migration, not to hide in a
/// crowd — get [`TEST_ANCHOR_RETENTION_INTERVAL`].
pub(crate) fn anchor_retention_interval(network: NetworkParams) -> AnchorRetentionInterval {
    match network {
        NetworkParams::Standard(MainNetwork) => AnchorRetentionInterval::ZIP_318,
        NetworkParams::Standard(TestNetwork) | NetworkParams::Custom { .. } => {
            TEST_ANCHOR_RETENTION_INTERVAL
        }
    }
}

/// The busy_timeout every connection onto the wallet database file must use while the slipstream
/// engine is a potential concurrent writer. Upstream sets none; a host write (or a migration-store
/// call) landing while the engine's writer holds the lock (`deleteAccount`/`importAccount`
/// mid-pass, or a write-behind commit) would otherwise die with an instant SQLITE_BUSY instead of
/// waiting. 15 s matches the engine's main-connection posture (wallet_session.rs). Behavior-neutral
/// for the legacy engine: it has no concurrent writer to wait on, so the timeout never engages.
pub(crate) const WALLET_DB_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The system RNG's type, in the form the NU7 crates' APIs accept. The wallet type aliases name
/// it; everything else is generic over its RNG.
pub(crate) type SystemRng = rand::rand_core::UnwrapErr<rand::rngs::SysRng>;

/// The system RNG.
///
/// Functions below the FFI layer take their RNG as an argument, so the entry points are where
/// it comes into being and where a caller can see that randomness is involved.
pub(crate) fn system_rng() -> SystemRng {
    rand::rand_core::UnwrapErr(rand::rngs::SysRng)
}

/// How [`wallet_db_connection`] may touch the wallet database file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalletDbAccess {
    /// Reads and writes, through SQLite's default open, which creates the file when it is missing.
    /// Only `zcashlc_init_data_database` may rely on that. A caller that must not create a wallet
    /// first asks SQLite whether the database exists, through a [`WalletDbAccess::ReadOnly`] open,
    /// which cannot create it. A filesystem check would not do, because the path may be a `file:`
    /// URI, which only SQLite resolves.
    ReadWrite,
    /// Reads only. The connection can neither write to the file nor create it, so a pure read path
    /// that strays into a write fails with `SQLITE_READONLY` instead of changing the wallet.
    ReadOnly,
}

/// Opens a connection onto the wallet database at `path` with the setup a wallet handle needs:
/// [`WALLET_DB_BUSY_TIMEOUT`], and the array module that [`WalletDb::from_connection`] requires to
/// be loaded already. The handles [`wallet_db`] and [`wallet_db_read_only`] build, the migration
/// store's connection, and the connection the block-rate read opens all come from here, so none of
/// them can drift from the others' lock wait.
///
/// `path` may be a SQLite `file:` URI, which is what the Swift SDK passes, and both accesses open
/// with the URI flag (the read-write one through rusqlite's default flags), so resolving one does
/// not depend on how SQLite was compiled.
pub(crate) fn wallet_db_connection(
    path: &Path,
    access: WalletDbAccess,
) -> rusqlite::Result<rusqlite::Connection> {
    let conn = match access {
        WalletDbAccess::ReadWrite => rusqlite::Connection::open(path)?,
        WalletDbAccess::ReadOnly => rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?,
    };
    conn.busy_timeout(WALLET_DB_BUSY_TIMEOUT)?;
    rusqlite::vtab::array::load_module(&conn)?;
    Ok(conn)
}

/// Refuses a wallet-database path where no database exists, before any connection that could
/// create it is opened.
///
/// Only `zcashlc_init_data_database` creates the wallet database, so no other call may let a
/// read-write open make SQLite create an empty file at a path for a wallet that was never
/// initialized, or whose database a wipe has just deleted. The path the platform passes may be a
/// SQLite `file:` URI, which only SQLite resolves, so asking the filesystem whether it exists would
/// refuse every real wallet. SQLite is asked instead, with a read-only open: that cannot create the
/// file, and it fails with `SQLITE_CANTOPEN` when there is none. SQLite reports that code for a file
/// that exists but cannot be opened too, for example on a permissions or data-protection failure, so
/// the refusal says "does not exist or cannot be opened". Its own message for that failure carries
/// the database path, so it is replaced by one that names no path, the same for both contexts.
/// `before` names what the caller was about to do.
pub(crate) fn require_wallet_db(db_path: &Path, before: &str) -> anyhow::Result<()> {
    match wallet_db_connection(db_path, WalletDbAccess::ReadOnly) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::CannotOpen => {
            Err(anyhow!(
                "the wallet database does not exist or cannot be opened; initialize it with \
                 zcashlc_init_data_database before {before}"
            ))
        }
        Err(e) => Err(anyhow!("Error checking for the wallet database: {e}")),
    }
}

/// Builds a WalletDb value from path data provided over the FFI, over a connection that
/// [`wallet_db_connection`] opens with `access`. [`wallet_db`] and [`wallet_db_read_only`] differ
/// only in the access they pass, so a handle is put together the same way for both.
///
/// A failed open is labelled by `access`. The read-write label is the one [`wallet_db`]'s callers
/// have always seen, so its error text does not change.
///
/// # Safety
///
/// Same contract as [`wallet_db`].
unsafe fn wallet_db_with_access<R: rand::CryptoRng>(
    rng: R,
    db_data: *const u8,
    db_data_len: usize,
    network: NetworkParams,
    access: WalletDbAccess,
) -> anyhow::Result<WalletDb<rusqlite::Connection, NetworkParams, SystemClock, R>> {
    let db_data = Path::new(OsStr::from_bytes(unsafe {
        slice::from_raw_parts(db_data, db_data_len)
    }));
    let conn = wallet_db_connection(db_data, access).map_err(|e| match access {
        WalletDbAccess::ReadWrite => anyhow!("Error opening wallet database connection: {}", e),
        WalletDbAccess::ReadOnly => {
            anyhow!("Error opening read-only wallet database connection: {}", e)
        }
    })?;
    Ok(WalletDb::from_connection(conn, network, SystemClock, rng)
        .with_anchor_retention_interval(anchor_retention_interval(network)))
}

/// Helper method for construcing a WalletDb value from path data provided over the FFI.
///
/// The returned handle retains its durable anchor checkpoints on the interval
/// [`anchor_retention_interval`] selects for `network`, which is also the grid the next pool
/// migration planned over this wallet will anchor to. [`wallet_db_with_access`] builds the handles
/// of both this function and [`wallet_db_read_only`], so that interval and that grid cannot be
/// configured inconsistently.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
unsafe fn wallet_db<R: rand::CryptoRng>(
    rng: R,
    db_data: *const u8,
    db_data_len: usize,
    network: NetworkParams,
) -> anyhow::Result<WalletDb<rusqlite::Connection, NetworkParams, SystemClock, R>> {
    unsafe {
        wallet_db_with_access(
            rng,
            db_data,
            db_data_len,
            network,
            WalletDbAccess::ReadWrite,
        )
    }
}

/// Read-only twin of [`wallet_db`]: the same handle over a [`WalletDbAccess::ReadOnly`]
/// connection, so neither the handle nor anything built on it can write to the wallet database,
/// or create it.
///
/// # Safety
///
/// Same contract as [`wallet_db`].
unsafe fn wallet_db_read_only<R: rand::CryptoRng>(
    rng: R,
    db_data: *const u8,
    db_data_len: usize,
    network: NetworkParams,
) -> anyhow::Result<WalletDb<rusqlite::Connection, NetworkParams, SystemClock, R>> {
    unsafe { wallet_db_with_access(rng, db_data, db_data_len, network, WalletDbAccess::ReadOnly) }
}

/// Helper method for construcing a FsBlockDb value from path data provided over the FFI.
///
/// # Safety
///
/// - `fsblock_db` must be non-null and valid for reads for `fsblock_db_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `fsblock_db` must not be mutated for the duration of the function call.
/// - The total size `fsblock_db_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
fn block_db(fsblock_db: *const u8, fsblock_db_len: usize) -> anyhow::Result<FsBlockDb> {
    let cache_db = Path::new(OsStr::from_bytes(unsafe {
        slice::from_raw_parts(fsblock_db, fsblock_db_len)
    }));
    FsBlockDb::for_path(cache_db)
        .map_err(|e| anyhow!("Error opening block source database connection: {}", e))
}

pub(crate) fn account_uuid_from_bytes(
    uuid_bytes: *const u8,
) -> Result<AccountUuid, TryFromSliceError> {
    let uuid_bytes = unsafe { slice::from_raw_parts(uuid_bytes, 16) };
    Ok(AccountUuid::from_uuid(Uuid::from_bytes(
        <[u8; 16]>::try_from(uuid_bytes)?,
    )))
}

// Per-target filter instead of a bare global level:
// upstream `zcash_client_backend` #[instrument]s every block and batch
// (~600k spans per fresh restore) at INFO, and through the os_log +
// signpost layers each span costs syscalls on the scan producer thread
// — measured as production pass1 3.4 s vs 0.5 s in the filtered
// CLI/probe (2026-07-08 A18 seal log). Cap that crate at WARN; the
// host-chosen level still governs everything else (engine logs
// unchanged). Mirrors the filter the CLI and bench probe ship since
// v0.6 P6.
fn log_targets(host: LevelFilter) -> tracing_subscriber::filter::Targets {
    tracing_subscriber::filter::Targets::new()
        .with_default(host)
        .with_target("zcash_client_backend", LevelFilter::WARN.min(host))
        // The network stack under the sync engine: h2 logs every frame it receives at DEBUG, tens
        // of thousands of events per resync, each through the os_log and signpost layers on the
        // connection threads themselves. At most WARN, and never above the host's level: each
        // target below is capped at `LevelFilter::WARN.min(host)` rather than a bare WARN
        // default, because a global WARN default would also silence the engine's own INFO
        // report lines whenever the host asks for INFO or more.
        .with_target("h2", LevelFilter::WARN.min(host))
        .with_target("hyper", LevelFilter::WARN.min(host))
        .with_target("hyper_util", LevelFilter::WARN.min(host))
        .with_target("rustls", LevelFilter::WARN.min(host))
        .with_target("tonic", LevelFilter::WARN.min(host))
        .with_target("tower", LevelFilter::WARN.min(host))
}

/// Initializes global Rust state, such as the logging infrastructure and threadpools.
///
/// It also installs the process-wide rustls crypto provider: the Slipstream engine's (aws-lc-rs,
/// with the hybrid post-quantum key exchange X25519MLKEM768 offered first), unless the host
/// installed one before. Call it before anything in the process starts TLS.
///
/// `log_level` defines how the Rust layer logs its events. These values are supported,
/// each level logging more information in addition to the earlier levels:
/// - `off`: The logs are completely disabled.
/// - `error`: Logs very serious errors.
/// - `warn`: Logs hazardous situations.
/// - `info`: Logs useful information.
/// - `debug`: Logs lower priority information.
/// - `trace`: Logs very low priority, often extremely verbose, information.
///
/// # Safety
///
/// - The memory pointed to by `log_level` must contain a valid nul terminator at the end
///   of the string.
/// - `log_level` must be valid for reads of bytes up to and including the nul terminator.
///   This means in particular:
///   - The entire memory range of this `CStr` must be contained within a single allocated
///     object!
/// - The memory referenced by the returned `CStr` must not be mutated for the duration of
///   the function call.
/// - The nul terminator must be within `isize::MAX` from `log_level`.
///
/// # Panics
///
/// This method panics if called more than once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_init_on_load(log_level: *const c_char) {
    let log_filter = if log_level.is_null() {
        eprintln!("log_level not provided, falling back on 'debug' level");
        LevelFilter::DEBUG
    } else {
        unsafe { CStr::from_ptr(log_level) }
            .to_str()
            .unwrap_or_else(|_| {
                eprintln!("log_level not UTF-8, falling back on 'debug' level");
                "debug"
            })
            .parse()
            .unwrap_or_else(|_| {
                eprintln!("log_level not a valid level, falling back on 'debug' level");
                LevelFilter::DEBUG
            })
    };

    let log_filter = log_targets(log_filter);

    // Set up the tracing layers for the Apple OS logging framework.
    #[cfg(target_vendor = "apple")]
    let (log_layer, signpost_layer) = os_log::layers("co.electriccoin.ios", "rust");

    // Install the `tracing` subscriber.
    let registry = tracing_subscriber::registry();
    #[cfg(target_vendor = "apple")]
    let registry = registry.with(log_layer).with(signpost_layer);
    registry.with(log_filter).init();

    // The process-wide rustls provider, before anything in the process can start TLS: the
    // engine's (aws-lc-rs, X25519MLKEM768 first), so that Arti's TLS to Tor relays and
    // `zcash_client_backend`'s Tor HTTP client offer the hybrid key exchange too. Right after the
    // subscriber, so that its outcome is logged. The Tor and voting paths call it again before
    // they create a TLS client, in case one of them runs first (`ohttp_engine`).
    ohttp_engine::install_tls_provider();

    // Freshness marker for the FFI layer itself (the engine's ENGINE_BUILD
    // can't see rust/ changes — this line is the slice-staleness truth for
    // the subscriber): greppable in device logs AND via `strings` on the
    // built slice.
    tracing::info!(
        zcashlc_build = "2026-09-30.v0.15-network-log-cap",
        "tracing initialized (zcash_client_backend and the network stack capped at min(host, WARN))"
    );

    // Log panics instead of writing them to stderr.
    log_panics::init();

    // Manually build the Rayon thread pool, so we can name the threads — and, on Apple
    // platforms, drop every worker to UTILITY QoS. Halo2 proving saturates all cores through
    // this pool for seconds per proof; at default priority that starves the UI (an app-open
    // prove sweep froze interactive screens for the sweep's whole duration). UTILITY keeps
    // full-width proving when the device is idle (the overnight BGTask path) while letting
    // user-interactive work preempt it. Thread count is deliberately unchanged. Interactive
    // proving sessions (voting) temporarily override the workers to USER_INITIATED via
    // interactive_qos.
    let pool_builder = rayon::ThreadPoolBuilder::new().thread_name(|i| format!("zc-rayon-{}", i));
    #[cfg(target_vendor = "apple")]
    let pool_builder = pool_builder.start_handler(|_| {
        unsafe {
            let _ = crate::darwin_qos::pthread_set_qos_class_self_np(
                crate::darwin_qos::QOS_CLASS_UTILITY,
                0,
            );
        }
        // Recorded so an interactive proving session (voting) can temporarily
        // override these workers to USER_INITIATED; see interactive_qos.
        crate::interactive_qos::register_current_thread();
    });
    pool_builder.build_global().expect("Only initialized once");

    debug!("Rust backend has been initialized successfully");
    cfg_if::cfg_if! {
        if #[cfg(debug_assertions)] {
            debug!("WARNING! Debugging enabled! This will likely slow things down 10X!");
        } else {
            debug!("Release enabled (congrats, this is NOT a debug build).");
        }
    }
}

/// Returns the length of the last error message to be logged.
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_last_error_length() -> i32 {
    ffi_helpers::error_handling::last_error_length()
}

/// Copies the last error message into the provided allocated buffer.
///
/// # Safety
///
/// - `buf` must be non-null and valid for reads for `length` bytes, and it must have an alignment
///   of `1`.
/// - The memory referenced by `buf` must not be mutated for the duration of the function call.
/// - The total size `length` must be no larger than `isize::MAX`. See the safety documentation of
///   pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_error_message_utf8(buf: *mut c_char, length: i32) -> i32 {
    unsafe { ffi_helpers::error_handling::error_message_utf8(buf, length) }
}

/// Clears the record of the last error message.
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_clear_last_error() {
    ffi_helpers::error_handling::clear_last_error()
}

/// Sets up the internal structure of the data database.  The value for `seed` may be provided as a
/// null pointer if the caller wishes to attempt migrations without providing the wallet's seed
/// value.
///
/// Returns:
/// - 0 if successful.
/// - 1 if the seed must be provided in order to execute the requested migrations
/// - 2 if the provided seed is not relevant to any of the derived accounts in the wallet.
/// - -1 on error.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_init_data_database(
    db_data: *const u8,
    db_data_len: usize,
    seed: *const u8,
    seed_len: usize,
    network_id: u32,
) -> i32 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let seed = if seed.is_null() {
            None
        } else {
            Some(Secret::new(
                (unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec(),
            ))
        };

        let migrator = ext_schema::wallet_migrator();
        let migrator = match seed {
            Some(seed) => migrator.with_seed(seed),
            None => migrator,
        };
        match migrator.init_or_migrate(&mut db_data) {
            Ok(_) => Ok(0),
            Err(e)
                if matches!(
                    e.source().and_then(|e| e.downcast_ref()),
                    Some(&WalletMigrationError::SeedRequired),
                ) =>
            {
                Ok(1)
            }
            Err(e)
                if matches!(
                    e.source().and_then(|e| e.downcast_ref()),
                    Some(&WalletMigrationError::SeedNotRelevant),
                ) =>
            {
                Ok(2)
            }
            Err(e) => Err(anyhow!("Error while initializing data DB: {}", e)),
        }
    });
    unwrap_exc_or(res, -1)
}

/// Returns a list of the accounts in the wallet.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_accounts`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_list_accounts(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) -> *mut ffi::Accounts {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        Ok(ffi::Accounts::ptr_from_vec(
            db_data
                .get_account_ids()?
                .into_iter()
                .map(ffi::Uuid::new)
                .collect::<Vec<_>>(),
        ))
    });
    unwrap_exc_or_null(res)
}

/// Returns the account data for the specified account identifier, or the [`ffi::Account::NOT_FOUND`]
/// sentinel value if the account id does not correspond to an account in the wallet.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_free_account`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_account(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::Account {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        Ok(Box::into_raw(Box::new(
            db_data
                .get_account(account_uuid)?
                .map_or(Ok(ffi::Account::NOT_FOUND), |account| {
                    ffi::Account::from_account(&account, &network)
                })?,
        )))
    });
    unwrap_exc_or_null(res)
}

/// Returns the conditions for Move to Quantum Safe to be available for the account: whether it is
/// derived from the wallet's seed, and whether NU8 is active at the block after the wallet's chain
/// tip (never, for a wallet that has not scanned). On mainnet both can hold once NU8 activates.
///
/// Returns null on error, including an `account_uuid_bytes` that is not an account of the wallet;
/// the error is available through `zcashlc_last_error_message`.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`ffi::zcashlc_free_quantum_safe_conditions`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_quantum_safe_conditions(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::QuantumSafeConditions {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db_read_only(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let conditions = quantum_safe::quantum_safe_conditions(&db_data, &network, account_uuid)?;
        Ok(Box::into_raw(Box::new(ffi::QuantumSafeConditions::from(
            conditions,
        ))))
    });
    unwrap_exc_or_null(res)
}

/// Sets up the account's post-quantum P2SH receiver from its seed, as specified in ZIP 333, for a
/// wallet opened without the seed.
///
/// librustzcash sets up the receivers itself: whenever [`zcashlc_init_data_database`] is given the
/// seed, for every account the seed derives, and when [`zcashlc_create_account`] creates an
/// account. It stores the receiver each account requests, key index 0 under ZIP 333's window of
/// one, so that the wallet can issue the account's post-quantum address, and registers the
/// receiver's public key, so that the wallet can spend the coins it receives. This call asks it to
/// do the same, once `seed` is known to be the account's, by opening the wallet with the seed
/// through the same migrator as [`zcashlc_init_data_database`], and then checks that the account
/// holds its receiver at key index 0 with its key. A second call changes nothing.
///
/// `seed` must be the seed the account was derived from; it is checked against the account before
/// librustzcash is given it, and it never enters an error message or a log line.
///
/// Returns `true` on success. Returns `false` on failure, with the error report's kind set to:
/// - [`ErrorKind::AccountNotFound`] when the wallet has no such account;
/// - [`ErrorKind::QuantumSafeAccountNotSeedDerived`] for an account not derived from a seed (a
///   Ledger, Keystone or view-only account);
/// - [`ErrorKind::QuantumSafeSeedMismatch`] when `seed` is not the account's seed, in which case
///   nothing was set up;
/// - [`ErrorKind::QuantumSafeDerivationRefused`] when librustzcash opened the wallet with the seed
///   but the account still holds no receiver with a registered key at key index 0;
/// - [`ErrorKind::Unclassified`] when the wallet cannot be read or librustzcash fails to set up
///   the receivers, including when it cannot derive a key.
///
/// The wallet database is never created by this call: a missing one is refused.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_provision_pq_receivers(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    seed: *const u8,
    seed_len: usize,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let seed = Secret::new((unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec());
        // `wallet_db` opens read-write, which creates a missing database file. Setup that was still
        // waiting for the database when a wipe deleted it must not leave an empty one behind.
        let db_path = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(db_data, db_data_len)
        }));
        require_wallet_db(db_path, "provisioning post-quantum receivers")?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        quantum_safe::provision_pq_receivers(&mut db_data, account_uuid, seed)
            .map_err(quantum_safe::ProvisionReceiversError::into_ffi_error)?;
        debug!("provision_pq_receivers: the account's post-quantum receiver is set up");
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Returns the account's post-quantum P2SH address: a Unified Address whose only receiver is a
/// post-quantum P2SH receiver, encoded for the network. When the wallet has issued none for the
/// account, it issues one now, from the account's stored receivers, and records it as issued at the
/// wallet's chain tip. Once one is issued, every call returns that same address, whether or not it
/// has been paid: this call never issues a second one. No seed is needed:
/// the receivers are read from the wallet. The wallet finds payments to this address through the
/// post-quantum history requests of [`zcashlc_transaction_data_requests`], once the caller answers
/// them from a server that supports post-quantum transparent addresses.
///
/// Returns null on failure, with the error report's kind set to:
/// - [`ErrorKind::AccountNotFound`] when the wallet has no such account;
/// - [`ErrorKind::ScanRequired`] when the wallet knows no chain tip yet, as before its first scan;
/// - [`ErrorKind::QuantumSafeReceiversNotProvisioned`] when the wallet has no stored receiver of the
///   account left to issue, as for an account whose receivers are not set up yet: set them up (see
///   `zcashlc_provision_pq_receivers`), then call again;
/// - [`ErrorKind::QuantumSafeAddressWindowFull`] when every receiver of the account's issue window
///   is already used, so the wallet has none left to issue. This can happen only before the
///   account's address is issued;
/// - [`ErrorKind::Unclassified`] when the wallet cannot be read or written.
///
/// Nothing is written when the call fails. The wallet database is never created by this call: a
/// missing one is refused.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_string_free`] to free the memory associated with the returned pointer when done
///   using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_quantum_safe_address(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut c_char {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        // `wallet_db` opens read-write, which creates a missing database file. A call still waiting
        // for the database when a wipe deleted it must not leave an empty one behind.
        let db_path = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(db_data, db_data_len)
        }));
        require_wallet_db(db_path, "issuing a post-quantum address")?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let address = quantum_safe::quantum_safe_address(&mut db_data, account_uuid)
            .map_err(quantum_safe::QuantumSafeAddressError::into_ffi_error)?;
        Ok(CString::new(address.encode(&network))?.into_raw())
    });
    unwrap_exc_or_null(res)
}

/// The result of [`zcashlc_quote_quantum_safe_move`] when it fails. The fee of a move is never
/// negative, so the result cannot be mistaken for one.
const QUOTE_QUANTUM_SAFE_MOVE_FAILED: i64 = -1;

/// Prices the move of the account's funds to its post-quantum receiver: the fee, in zatoshis, of the
/// transaction `zcashlc_propose_quantum_safe_move` proposes for the same `sources`. The move pays
/// the account's post-quantum receiver at external index 0, which librustzcash stores when it sets
/// up the account's receivers, and it deducts the fee from the payment. The quote is returned even
/// when the selected value would pay only the fee. Nothing is written.
///
/// Returns `-1` on failure, with the error report's kind set to one of:
/// - [`ErrorKind::PqTransferNoReceiver`] when the account's post-quantum receiver at external index
///   0 is not stored, as for an account whose receivers are not set up yet;
/// - [`ErrorKind::PqTransferNoIronwoodReceiver`] when the move leaves change and the account has no
///   Ironwood receiver to return it to;
/// - [`ErrorKind::PqTransferInsufficientSource`] when a shielded source cannot give the requested
///   value, or, for a source that takes everything, holds notes that are not spendable yet;
/// - [`ErrorKind::PqTransferExactLegacyUnsupported`] when `sources` takes legacy transparent funds
///   in an exact amount, which cannot be done;
/// - [`ErrorKind::ShieldingIncomplete`] when the move would leave worthwhile legacy transparent
///   funds behind;
/// - [`ErrorKind::IncompatibleTxVersion`] when NU8 is not active at the next block;
/// - [`ErrorKind::ScanRequired`] when the wallet has not scanned far enough to select inputs;
/// - [`ErrorKind::Unclassified`] when the wallet cannot be read.
///
/// The quote does not fail with [`ErrorKind::PqPaymentBelowDustThreshold`] or
/// [`ErrorKind::InsufficientFunds`]: only the proposal does, when what the move pays after the fee
/// is below the smallest amount a post-quantum output may carry or does not cover it.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `sources` is read by value; see [`ffi::QuantumSafeMoveSources`] for what it may hold.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_quote_quantum_safe_move(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    sources: ffi::QuantumSafeMoveSources,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> i64 {
    let res = catch_panic(|| {
        let sources = quantum_safe::move_sources(&sources)?;
        let network = parse_network(network_id)?;
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;
        let db_data = unsafe { wallet_db_read_only(system_rng(), db_data, db_data_len, network)? };

        let fee = quantum_safe::quote_move(
            &db_data,
            &network,
            account_uuid,
            sources,
            confirmations_policy,
        )?;
        Ok(i64::from(ZatBalance::from(fee)))
    });
    unwrap_exc_or(res, QUOTE_QUANTUM_SAFE_MOVE_FAILED)
}

/// Proposes the move of the account's funds to its post-quantum receiver: one version 7 transaction
/// that pays the account's post-quantum receiver at external index 0, which librustzcash stores
/// when it sets up the account's receivers, from the pools `sources` chooses. The fee is deducted
/// from the payment, and change returns as one internal Ironwood note. The proposal is returned as
/// `zcashlc_propose_transfer` returns one, and can be authorized and made ready for submission to
/// the network with `zcashlc_create_proposed_transaction`. The wallet is not modified.
///
/// Returns null on failure, with the error report's kind set to one of:
/// - [`ErrorKind::PqTransferNoReceiver`] when the account's post-quantum receiver at external index
///   0 is not stored, as for an account whose receivers are not set up yet;
/// - [`ErrorKind::PqTransferNoIronwoodReceiver`] when the move leaves change and the account has no
///   Ironwood receiver to return it to;
/// - [`ErrorKind::PqPaymentBelowDustThreshold`] when what the move pays, after the fee, is below the
///   smallest amount a post-quantum output may carry;
/// - [`ErrorKind::PqTransferInsufficientSource`] when a shielded source cannot give the requested
///   value, or, for a source that takes everything, holds notes that are not spendable yet;
/// - [`ErrorKind::PqTransferExactLegacyUnsupported`] when `sources` takes legacy transparent funds
///   in an exact amount, which cannot be done;
/// - [`ErrorKind::ShieldingIncomplete`] when the move would leave worthwhile legacy transparent
///   funds behind;
/// - [`ErrorKind::IncompatibleTxVersion`] when NU8 is not active at the next block;
/// - [`ErrorKind::InsufficientFunds`] when the selected value does not cover the fee and a positive
///   payment, with its amounts;
/// - [`ErrorKind::ScanRequired`] when the wallet has not scanned far enough to select inputs.
/// - [`ErrorKind::Unclassified`] when the wallet cannot be read.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `sources` is read by value; see [`ffi::QuantumSafeMoveSources`] for what it may hold.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_propose_quantum_safe_move(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    sources: ffi::QuantumSafeMoveSources,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let sources = quantum_safe::move_sources(&sources)?;
        let network = parse_network(network_id)?;
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;
        let db_data = unsafe { wallet_db_read_only(system_rng(), db_data, db_data_len, network)? };

        let proposal = quantum_safe::propose_move(
            &db_data,
            &network,
            account_uuid,
            sources,
            confirmations_policy,
        )?;

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();

        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

/// Adds the next available account-level spend authority, given the current set of [ZIP 316]
/// account identifiers known, to the wallet database.
///
/// Returns the newly created [ZIP 316] account identifier, along with the binary encoding of the
/// [`UnifiedSpendingKey`] for the newly created account.  The caller should manage the memory of
/// (and store) the returned spending keys in a secure fashion.
///
/// If `seed` was imported from a backup and this method is being used to restore a
/// previous wallet state, you should use this method to add all of the desired
/// accounts before scanning the chain from the seed's birthday height.
///
/// By convention, wallets should only allow a new account to be generated after funds
/// have been received by the currently available account (in order to enable
/// automated account recovery).
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
/// - `treestate` must be non-null and valid for reads for `treestate_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `treestate` must not be mutated for the duration of the function call.
/// - The total size `treestate_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_binary_key`] to free the memory associated with the returned pointer when
///   you are finished using it.
///
/// [ZIP 316]: https://zips.z.cash/zip-0316
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_create_account(
    db_data: *const u8,
    db_data_len: usize,
    seed: *const u8,
    seed_len: usize,
    treestate: *const u8,
    treestate_len: usize,
    recover_until: i64,
    network_id: u32,
    account_name: *const c_char,
    key_source: *const c_char,
) -> *mut ffi::BinaryKey {
    use zcash_client_backend::data_api::BirthdayError;

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let seed = Secret::new((unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec());
        let treestate =
            TreeState::decode(unsafe { slice::from_raw_parts(treestate, treestate_len) })
                .map_err(|e| anyhow!("Invalid TreeState: {}", e))?;
        let recover_until = recover_until.try_into().ok();

        let birthday =
            AccountBirthday::from_treestate(treestate, recover_until).map_err(|e| match e {
                BirthdayError::HeightInvalid(e) => {
                    anyhow!("Invalid TreeState: Invalid height: {}", e)
                }
                BirthdayError::Decode(e) => {
                    anyhow!("Invalid TreeState: Invalid frontier encoding: {}", e)
                }
                // `BirthdayError` is `#[non_exhaustive]`; this arm is unreachable
                // against enum versions that expose only the variants above.
                #[allow(unreachable_patterns)]
                _ => anyhow!("Invalid TreeState: unrecognized birthday error"),
            })?;

        let account_name = unsafe { CStr::from_ptr(account_name).to_str()? };
        let key_source = (!key_source.is_null())
            .then(|| unsafe { CStr::from_ptr(key_source).to_str() })
            .transpose()?;

        let (account_uuid, usk) = db_data
            .create_account(account_name, &seed, &birthday, key_source)
            .map_err(|e| anyhow!("Error while initializing accounts: {}", e))?;

        let encoded = usk.to_bytes(Era::Orchard);
        Ok(Box::into_raw(Box::new(ffi::BinaryKey::new(
            account_uuid,
            encoded.expose_secret().to_vec(),
        ))))
    });
    unwrap_exc_or_null(res)
}

/// Adds a new account to the wallet by importing the UFVK that will be used to detect incoming
/// payments.
///
/// Derivation metadata may optionally be included. To indicate that no derivation metadata is
/// available, the `seed_fingerprint` argument should be set to the null pointer and
/// `hd_account_index` should be set to the value `u32::MAX`. Derivation metadata will not be
/// stored unless both the seed fingerprint and the HD account index are provided.
///
/// Returns the globally unique identifier for the account.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `ufvk` must be non-null and must point to a null-terminated UTF-8 string.
/// - `treestate` must be non-null and valid for reads for `treestate_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `treestate` must not be mutated for the duration of the function call.
/// - The total size `treestate_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed_fingerprint` must either be either null or valid for reads for 32 bytes, and it must
///   have an alignment of `1`.
///
/// - Call [`zcashlc_free_ffi_uuid`] to free the memory associated with the returned pointer when
///   you are finished using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_import_account_ufvk(
    db_data: *const u8,
    db_data_len: usize,
    ufvk: *const c_char,
    treestate: *const u8,
    treestate_len: usize,
    recover_until: i64,
    network_id: u32,
    purpose: u32,
    account_name: *const c_char,
    key_source: *const c_char,
    seed_fingerprint: *const u8,
    hd_account_index_raw: u32,
) -> *mut ffi::Uuid {
    use zcash_client_backend::data_api::BirthdayError;

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let ufvk_str = unsafe { CStr::from_ptr(ufvk).to_str()? };
        // The message is fixed on purpose: the value is a viewing key, and neither it nor the
        // decoder's description of it may reach error text that ends up in app logs.
        let ufvk = UnifiedFullViewingKey::decode(&network, ufvk_str)
            .map_err(|_| anyhow!("The value did not decode as a valid UFVK"))?;
        let treestate =
            TreeState::decode(unsafe { slice::from_raw_parts(treestate, treestate_len) })
                .map_err(|e| anyhow!("Invalid TreeState: {}", e))?;
        let recover_until = recover_until.try_into().ok();

        let birthday =
            AccountBirthday::from_treestate(treestate, recover_until).map_err(|e| match e {
                BirthdayError::HeightInvalid(e) => {
                    anyhow!("Invalid TreeState: Invalid height: {}", e)
                }
                BirthdayError::Decode(e) => {
                    anyhow!("Invalid TreeState: Invalid frontier encoding: {}", e)
                }
                // `BirthdayError` is `#[non_exhaustive]`; this arm is unreachable
                // against enum versions that expose only the variants above.
                #[allow(unreachable_patterns)]
                _ => anyhow!("Invalid TreeState: unrecognized birthday error"),
            })?;

        let hd_account_index = zip32::AccountId::try_from(hd_account_index_raw).ok();
        let seed_fp = (!seed_fingerprint.is_null())
            .then(|| {
                <[u8; 32]>::try_from(unsafe { slice::from_raw_parts(seed_fingerprint, 32) })
                    .ok()
                    .map(SeedFingerprint::from_bytes)
            })
            .flatten();

        if hd_account_index.is_some() != seed_fp.is_some() {
            return Err(anyhow!(
                "Seed fingerprint and ZIP 32 account index must either both be valid or both be absent/invalid."
            ));
        }

        let derivation = seed_fp
            .zip(hd_account_index)
            .map(|(fp, idx)| Zip32Derivation::new(fp, idx));

        let purpose = match purpose {
            0 => Ok(AccountPurpose::Spending { derivation }),
            1 => Ok(AccountPurpose::ViewOnly),
            _ => Err(anyhow!(
                "Account purpose must be either 0 (Spending) or 1 (ViewOnly)"
            )),
        }?;

        let account_name = unsafe { CStr::from_ptr(account_name).to_str()? };
        let key_source = (!key_source.is_null())
            .then(|| unsafe { CStr::from_ptr(key_source).to_str() })
            .transpose()?;

        let account = db_data
            .import_account_ufvk(account_name, &ufvk, &birthday, purpose, key_source)
            .map_err(|e| anyhow!("Error while initializing accounts: {}", e))?;

        Ok(Box::into_raw(Box::new(ffi::Uuid::new(account.id()))))
    });
    unwrap_exc_or_null(res)
}

/// The fixed `CorruptedData` message of `zcash_client_sqlite`'s viewing key lookup when the
/// incoming viewing key items of a key match more than one account. If librustzcash rewords it,
/// `overlap_multiple_accounts_reports_kind_4` fails.
const MULTIPLE_ACCOUNTS_MATCHED_UIVK: &str = "Multiple account records matched the provided UIVK";

/// Classifies what importing `candidate` would do to `existing`, an account that the wallet
/// matched to it on at least one incoming viewing key item. The predicates are the ones
/// `zcash_client_sqlite` applies when an imported UFVK meets an existing account.
///
/// The import replaces the account's viewing key exactly when `candidate` subsumes the account's
/// incoming viewing key items and the account's viewing key does not already subsume `candidate`.
/// Every other pair fails the import with an account collision; those are split here into a
/// candidate the account already covers and one it does not.
fn classify_account_key_overlap<A: Account>(
    existing: &A,
    candidate: &UnifiedFullViewingKey,
) -> ffi::AccountKeyOverlapKind {
    if existing
        .ufvk()
        .is_some_and(|existing_ufvk| existing_ufvk.subsumes_ufvk(candidate))
    {
        ffi::AccountKeyOverlapKind::AlreadyImported
    } else if candidate.subsumes_uivk(&existing.uivk()) {
        ffi::AccountKeyOverlapKind::WouldUpgrade
    } else {
        ffi::AccountKeyOverlapKind::Conflicting
    }
}

/// Finds the account in `wallet` that shares at least one incoming viewing key item with
/// `candidate`, and what importing `candidate` would do to it. The account is returned for the
/// kinds `AlreadyImported`, `WouldUpgrade` and `Conflicting`, and not for the others.
///
/// The match is [`WalletRead::get_account_for_ufvk`], which compares the Orchard, Sapling and
/// P2PKH incoming viewing key items: the lookup an import runs first. When the items match more
/// than one account, that lookup fails as the import does, and this reports
/// [`ffi::AccountKeyOverlapKind::MultipleAccounts`]. Any other failure is returned as it is.
fn find_account_key_overlap<W>(
    wallet: &W,
    candidate: &UnifiedFullViewingKey,
) -> Result<(ffi::AccountKeyOverlapKind, Option<W::Account>), SqliteClientError>
where
    W: WalletRead<Error = SqliteClientError>,
{
    match wallet.get_account_for_ufvk(candidate) {
        Ok(Some(account)) => Ok((
            classify_account_key_overlap(&account, candidate),
            Some(account),
        )),
        Ok(None) => Ok((ffi::AccountKeyOverlapKind::None, None)),
        Err(SqliteClientError::CorruptedData(msg)) if msg == MULTIPLE_ACCOUNTS_MATCHED_UIVK => {
            Ok((ffi::AccountKeyOverlapKind::MultipleAccounts, None))
        }
        Err(e) => Err(e),
    }
}

/// Finds the account in the wallet that shares an incoming viewing key component (Orchard,
/// Sapling or transparent P2PKH) with the provided unified full viewing key, and reports what
/// importing the key with [`zcashlc_import_account_ufvk`] would do to it. Whitespace around the
/// key is ignored. The wallet database is opened read-only, so it is never changed.
///
/// The `kind` of the returned [`ffi::AccountKeyOverlap`] is one of:
/// - `None`: no account shares a component, so the import adds an account;
/// - `AlreadyImported`: the account's viewing key already covers every item of the key, so the
///   import fails;
/// - `WouldUpgrade`: the key carries every incoming viewing key item of the account and something
///   its viewing key does not cover, so the import adds no account but replaces the account's
///   viewing key with the key;
/// - `Conflicting`: the key shares a component with the account but lacks or changes another, so
///   the import fails;
/// - `MultipleAccounts`: the key's components match more than one account, so the import fails.
///
/// Its `account` is that account, or [`ffi::Account::NOT_FOUND`] for `None` and
/// `MultipleAccounts`.
///
/// Returns null on an error: a null key, a key that is not UTF-8 or is not a unified full viewing
/// key for `network_id`, an invalid `network_id`, a wallet database that cannot be read, or a
/// panic. The last error is set, and never contains any part of the key.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `ufvk` must be null or must point to a null-terminated string.
/// - The memory referenced by `ufvk` must not be mutated for the duration of the function call.
/// - Call [`ffi::zcashlc_free_account_key_overlap`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_find_account_key_overlap(
    db_data: *const u8,
    db_data_len: usize,
    ufvk: *const c_char,
    network_id: u32,
) -> *mut ffi::AccountKeyOverlap {
    let res = catch_panic(|| {
        if ufvk.is_null() {
            return Err(anyhow!("no unified full viewing key was supplied"));
        }
        let network = parse_network(network_id)?;
        let encoding = unsafe { CStr::from_ptr(ufvk) }
            .to_str()
            .map_err(|_| anyhow!("the unified full viewing key is not UTF-8"))?;
        let (_, candidate) = derivation::decode_ufvk(&network, encoding)?;
        let db_data = unsafe { wallet_db_read_only(system_rng(), db_data, db_data_len, network)? };

        let (kind, account) = find_account_key_overlap(&db_data, &candidate).map_err(|e| {
            anyhow!("Error while finding the account that shares a viewing key component: {e}")
        })?;
        let account = account.map_or(Ok(ffi::Account::NOT_FOUND), |account| {
            ffi::Account::from_account(&account, &network)
        })?;
        Ok(Box::into_raw(Box::new(ffi::AccountKeyOverlap {
            kind,
            account,
        })))
    });
    unwrap_exc_or_null(res)
}

/// Checks whether the given seed is relevant to any of the accounts in the wallet.
///
/// Returns:
/// - `1` for `Ok(true)`.
/// - `0` for `Ok(false)`.
/// - `-1` for `Err(_)`.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_is_seed_relevant_to_any_derived_account(
    db_data: *const u8,
    db_data_len: usize,
    seed: *const u8,
    seed_len: usize,
    network_id: u32,
) -> i8 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let seed = Secret::new((unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec());

        // Replicate the logic from `initWalletDb`. `NoDerivedAccounts` (the
        // wallet has accounts but all are imported, e.g. hardware-wallet UFVKs)
        // is treated as relevant like `NoAccounts`: there is no seed-derived
        // account for the seed to conflict with, so opening must not be blocked.
        // Only `NotRelevant` — the seed derives none of the existing *derived*
        // accounts — is a genuine mismatch.
        Ok(match db_data.seed_relevance_to_derived_accounts(&seed)? {
            SeedRelevance::Relevant { .. }
            | SeedRelevance::NoAccounts
            | SeedRelevance::NoDerivedAccounts => 1,
            SeedRelevance::NotRelevant => 0,
        })
    });
    unwrap_exc_or(res, -1)
}

/// Deletes the specified account, and all transactions that exclusively involve it, from the
/// wallet database.
///
/// WARNING: This is a destructive operation and may result in the permanent loss of
/// potentially important information that is not recoverable from chain data, including:
/// * Data about transactions sent by the account for which [`OvkPolicy::Discard`] (or
///   [`OvkPolicy::Custom`] with random OVKs) was used;
/// * Data related to transactions that the account attempted to send that expired or were
///   otherwise invalidated without having been mined in the main chain;
/// * Data related to transactions that were observed in the mempool as having inputs or
///   outputs that involved the account, but that were never mined in the main chain;
/// * Data related to transactions that were received by the wallet in a mined block, where
///   that block was later un-mined in a chain reorg and the transaction was either invalidated
///   or was never re-mined.
///
/// Returns `true` on success, or `false` if an error is raised.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
///
/// [`OvkPolicy::Discard`]: zcash_client_backend::wallet::OvkPolicy::Discard
/// [`OvkPolicy::Custom`]: zcash_client_backend::wallet::OvkPolicy::Custom
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_delete_account(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        db_data.delete_account(account_uuid)?;

        Ok(true)
    });

    unwrap_exc_or(res, false)
}

/// Sets the human-readable name of the specified account, replacing any name it had. The
/// account's keys and all other state are left unchanged.
///
/// Returns `true` on success, or `false` if an error is raised, including when no wallet database
/// exists at `db_data`, which this function never creates, when no account with the given UUID
/// exists in the wallet, and when `name` is null, empty or not valid UTF-8. Any other name is stored
/// as given.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `name` must be null or must point to a null-terminated string.
/// - The memory referenced by `name` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_set_account_name(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    name: *const c_char,
) -> bool {
    let res = catch_panic(|| {
        if name.is_null() {
            return Err(anyhow!("no account name was supplied"));
        }
        let network = parse_network(network_id)?;
        // `wallet_db` opens read-write, which creates a missing database file. A rename that was
        // still waiting for the database when a wipe deleted it must not leave an empty one behind.
        let db_path = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(db_data, db_data_len)
        }));
        require_wallet_db(db_path, "renaming an account")?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let name = unsafe { CStr::from_ptr(name).to_str()? };
        if name.is_empty() {
            return Err(anyhow!("the account name is empty"));
        }

        db_data.set_account_name(account_uuid, name)?;

        Ok(true)
    });

    unwrap_exc_or(res, false)
}

/// A private utility function to reduce duplication across functions that take an USK
/// across the FFI. `usk_ptr` should point to an array of `usk_len` bytes containing
/// a unified spending key encoded as returned from the `zcashlc_create_account` or
/// `zcashlc_derive_spending_key` functions. Callers should reproduce the following
/// safety documentation.
///
/// # Safety
///
/// - `usk_ptr` must be non-null and must point to an array of `usk_len` bytes.
/// - The memory referenced by `usk_ptr` must not be mutated for the duration of the function call.
/// - The total size `usk_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
pub(crate) unsafe fn decode_usk(
    usk_ptr: *const u8,
    usk_len: usize,
) -> anyhow::Result<UnifiedSpendingKey> {
    let usk_bytes = unsafe { slice::from_raw_parts(usk_ptr, usk_len) };

    // The remainder of the function is safe.
    let usk = UnifiedSpendingKey::from_bytes(Era::Orchard, usk_bytes).map_err(|e| match e {
        DecodingError::EraMismatch(era) => anyhow!(
            "Spending key was from era {:?}, but {:?} was expected.",
            era,
            Era::Orchard
        ),
        e => anyhow!(
            "An error occurred decoding the provided unified spending key: {:?}",
            e
        ),
    })?;

    // The encoding also carries a key for any non-empty subset of the protocols, but every key
    // `zcashlc_create_account` and `zcashlc_derive_spending_key` return holds all three, and the
    // callers of this function rely on it.
    let missing = [
        ("transparent", usk.transparent().is_none()),
        ("Sapling", usk.sapling().is_none()),
        ("Orchard", usk.orchard().is_none()),
    ]
    .into_iter()
    .find_map(|(protocol, missing)| missing.then_some(protocol));
    match missing {
        Some(protocol) => Err(anyhow!(
            "The provided unified spending key has no {protocol} spending key"
        )),
        None => Ok(usk),
    }
}

/// Returns the most-recently-generated unified payment address for the specified account.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_string_free`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_current_address(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    network_id: u32,
) -> *mut c_char {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        match db_data.get_last_generated_address_matching(
            account_uuid,
            UnifiedAddressRequest::AllAvailableKeys,
        ) {
            Ok(Some(ua)) => {
                let address_str = ua.encode(&network);
                Ok(CString::new(address_str).unwrap().into_raw())
            }
            Ok(None) => Err(anyhow!(
                "No payment address was available for account {:?}",
                account_uuid
            )),
            Err(e) => Err(anyhow!("Error while fetching address: {}", e)),
        }
    });
    unwrap_exc_or_null(res)
}

/// Generates and returns an ephemeral address for one-time use, such as when receiving a swap from
/// a decentralized exchange.
///
/// A reservation never expires: an unpaid single-use address keeps counting toward the gap
/// limit, and a paid one frees the window only after its payment has 100 confirmations. When the
/// account has reached the gap limit, the call returns null and the error report carries
/// [`ErrorKind::GapLimitReached`].
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_free_single_use_address`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_single_use_taddr(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::SingleUseTaddr {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let (addr, gap_position, gap_limit) =
            single_use_address::reserve_single_use_address(&mut db_data, account_uuid)
                .map_err(single_use_address::SingleUseAddressError::into_ffi_error)?;
        Ok(ffi::SingleUseTaddr::from_rust(
            &network,
            &addr,
            gap_position,
            gap_limit,
        ))
    });
    unwrap_exc_or_null(res)
}

bitflags! {
    /// A set of bitflags used to specify the types of receivers a unified address can contain. The
    /// flag bits chosen here for each receiver type are incidentally the same as those used for
    /// serialization in `zcash_client_sqlite`; consistency here isn't really meaningful but is
    /// less confusing than letting them diverge.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ReceiverFlags: u32 {
        /// The requested address can receive transparent p2pkh outputs.
        const P2PKH = 0b00000001;
        /// The requested address can receive Sapling outputs.
        const SAPLING = 0b00000100;
        /// The requested address can receive Orchard outputs.
        const ORCHARD = 0b00001000;
    }
}

impl ReceiverFlags {
    fn to_address_request(self) -> Result<UnifiedAddressRequest, ReceiverRequirementError> {
        UnifiedAddressRequest::custom(
            if self.contains(ReceiverFlags::ORCHARD) {
                ReceiverRequirement::Require
            } else {
                ReceiverRequirement::Omit
            },
            if self.contains(ReceiverFlags::SAPLING) {
                ReceiverRequirement::Require
            } else {
                ReceiverRequirement::Omit
            },
            if self.contains(ReceiverFlags::P2PKH) {
                ReceiverRequirement::Require
            } else {
                ReceiverRequirement::Omit
            },
        )
    }
}

/// Returns a newly-generated unified payment address for the specified account, with the next
/// available diversifier and the specified set of receivers.
///
/// The set of receivers to include in the generated address is specified by a byte which may have
/// any of the following bits set:
/// * P2PKH = 0b00000001
/// * SAPLING = 0b00000100
/// * ORCHARD = 0b00001000
///
/// For each bit set, a corresponding receiver will be required to be generated. If no
/// corresponding viewing key exists in the wallet for a required receiver, this will return an
/// error. At present, p2pkh-only unified addresses are not supported.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_string_free`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_next_available_address(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    network_id: u32,
    receiver_flags: u32,
) -> *mut c_char {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let receiver_flags = ReceiverFlags::from_bits(receiver_flags)
            .ok_or_else(|| anyhow!("Invalid unified address receiver flags {}", receiver_flags))?;
        let address_request = receiver_flags.to_address_request().map_err(|e| {
            anyhow!(
                "Could not generate a valid unified address for flags {}: {}",
                receiver_flags.bits(),
                e
            )
        })?;

        match db_data.get_next_available_address(account_uuid, address_request) {
            Ok(Some((ua, _))) => {
                let address_str = ua.encode(&network);
                Ok(CString::new(address_str).unwrap().into_raw())
            }
            Ok(None) => Err(anyhow!(
                "No payment address was available for account {:?}",
                account_uuid
            )),
            Err(e) => Err(anyhow!("Error while fetching address: {}", e)),
        }
    });
    unwrap_exc_or_null(res)
}

/// Returns a list of the transparent addresses that have been allocated for the provided account,
/// including potentially-unrevealed public-scope and private-scope (change) addresses within the
/// gap limit, which is currently set to 10 for public-scope addresses and 5 for change addresses.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_free_keys`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_list_transparent_receivers(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    network_id: u32,
) -> *mut ffi::EncodedKeys {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        // Zashi does not support standalone keys, so we do not request standalone receivers.
        match db_data.get_transparent_receivers(account_uuid, true, false) {
            Ok(receivers) => {
                // Only legacy receivers are listed: a post-quantum receiver has no transparent
                // address encoding.
                let keys = receivers
                    .keys()
                    .filter_map(TransparentReceiver::legacy)
                    .map(|receiver| {
                        let address_str = receiver.encode(&network);
                        ffi::EncodedKey::new(account_uuid, &address_str)
                    })
                    .collect::<Vec<_>>();

                Ok(ffi::EncodedKeys::ptr_from_vec(keys))
            }
            Err(e) => Err(anyhow!("Error while fetching transparent receivers: {}", e)),
        }
    });
    unwrap_exc_or_null(res)
}

/// The height a transparent balance is read at: the block after the chain tip.
///
/// The wallet's `get_target_and_anchor_heights` also resolves an anchor, and returns nothing until
/// every block from the newest checkpoint up to the policy depth is scanned. A balance never uses
/// the anchor, so asking for it would fail every read while the scan trails the tip, which is the
/// everyday case. This takes the same chain tip plus one that the wallet uses for its target.
fn transparent_target_height<DbT>(db: &DbT) -> anyhow::Result<wallet::TargetHeight>
where
    DbT: WalletRead,
    DbT::Error: std::fmt::Display,
{
    db.chain_height()
        .map_err(|e| anyhow!("Error while fetching chain height: {}", e))?
        .map(|tip| wallet::TargetHeight::from(tip + 1))
        .context("Target height not available; scan required.")
}

/// Returns the verified transparent balance for `address`, which ignores utxos that have been
/// received too recently and are not yet deemed spendable according to `confirmations_policy`.
///
/// Spendable means spendable in a payment ([`SpendPurpose::Payment`]), the rule a Quantum Safe move
/// selects its transparent inputs under: each output needs the policy's trusted or untrusted
/// confirmations, and the policy's zero-confirmation shielding allowance does not apply.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `address` must be non-null and must point to a null-terminated UTF-8 string.
/// - The memory referenced by `address` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_verified_transparent_balance(
    db_data: *const u8,
    db_data_len: usize,
    address: *const c_char,
    network_id: u32,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let addr = unsafe { CStr::from_ptr(address).to_str()? };
        let taddr = TransparentReceiver::from(TransparentAddress::decode(&network, addr)?);
        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;
        let target = transparent_target_height(&db_data)?;
        let utxos = db_data
            .get_spendable_transparent_outputs(
                &taddr,
                target,
                confirmations_policy,
                SpendPurpose::Payment,
                CoinbaseFilter::AllTransparentOutputs,
                LockFilter::Policy(&LockedInputPolicy::Exclude),
            )
            .map_err(|e| anyhow!("Error while fetching verified transparent balance: {}", e))?;
        let amount = utxos
            .iter()
            .map(|utxo| utxo.value())
            .sum::<Option<Zatoshis>>()
            .ok_or_else(|| anyhow!("Balance overflowed MAX_MONEY."))?;
        Ok(ZatBalance::from(amount).into())
    });
    unwrap_exc_or(res, -1)
}

/// A block height of a wallet summary that does not fit the `i32` the Swift bridge reads it as.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
enum SummaryHeightError {
    /// The height is above `i32::MAX`, which no chain this wallet syncs reaches.
    #[error("A wallet summary height does not fit the FFI height type.")]
    OutOfRange,
}

/// A height of a wallet summary, as the `i32` the Swift bridge reads.
fn ffi_summary_height(height: BlockHeight) -> Result<i32, SummaryHeightError> {
    i32::try_from(u32::from(height)).map_err(|_| SummaryHeightError::OutOfRange)
}

/// Why [`verified_legacy_transparent_value`] failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
enum VerifiedBalanceError<E: std::fmt::Debug + std::fmt::Display> {
    /// The wallet could not list the account's receivers or their spendable outputs.
    #[error("Error while fetching the verified transparent balance: {0}")]
    Source(E),
    /// The outputs' values sum to more than `MAX_MONEY`.
    #[error("Balance overflowed MAX_MONEY.")]
    Overflow,
}

/// The value of the account's spendable outputs at its legacy transparent receivers.
///
/// An output counts once a payment may spend it ([`SpendPurpose::Payment`]): with the trusted or
/// untrusted confirmations `confirmations_policy` requires of it, whatever its zero-confirmation
/// shielding allowance. That is the rule a Quantum Safe move selects its transparent inputs under.
///
/// A post-quantum coin is not part of the transparent balance: it is spent only by a user's
/// payment, and only when the shielded funds fall short, so `get_transparent_receivers`' watched
/// post-quantum receivers are left out.
fn verified_legacy_transparent_value<DbT>(
    db: &DbT,
    account: <DbT as WalletRead>::AccountId,
    target: wallet::TargetHeight,
    confirmations_policy: wallet::ConfirmationsPolicy,
) -> Result<Zatoshis, VerifiedBalanceError<<DbT as WalletRead>::Error>>
where
    DbT: WalletRead + InputSource<Error = <DbT as WalletRead>::Error>,
    <DbT as WalletRead>::Error: std::fmt::Debug + std::fmt::Display,
{
    // Zashi does not support standalone keys, so we do not request standalone receivers.
    let receivers = db
        .get_transparent_receivers(account, true, false)
        .map_err(VerifiedBalanceError::Source)?;
    let mut total = Zatoshis::ZERO;
    for receiver in receivers.keys().filter(|receiver| receiver.is_legacy()) {
        let outputs = db
            .get_spendable_transparent_outputs(
                receiver,
                target,
                confirmations_policy,
                SpendPurpose::Payment,
                CoinbaseFilter::AllTransparentOutputs,
                LockFilter::Policy(&LockedInputPolicy::Exclude),
            )
            .map_err(VerifiedBalanceError::Source)?;
        for output in outputs {
            total = (total + output.value()).ok_or(VerifiedBalanceError::Overflow)?;
        }
    }
    Ok(total)
}

/// Returns the verified transparent balance for `account`, which ignores utxos that have been
/// received too recently and are not yet deemed spendable according to `confirmations_policy`.
///
/// Spendable means spendable in a payment, as for [`zcashlc_get_verified_transparent_balance`]:
/// the policy's zero-confirmation shielding allowance does not apply.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_verified_transparent_balance_for_account(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let target = transparent_target_height(&db_data)?;
        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;
        let amount = verified_legacy_transparent_value(
            &db_data,
            account_uuid,
            target,
            confirmations_policy,
        )?;

        Ok(ZatBalance::from(amount).into())
    });
    unwrap_exc_or(res, -1)
}

/// Returns the balance for `address`, including all UTXOs that we know about.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `address` must be non-null and must point to a null-terminated UTF-8 string.
/// - The memory referenced by `address` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_total_transparent_balance(
    db_data: *const u8,
    db_data_len: usize,
    address: *const c_char,
    network_id: u32,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let addr = unsafe { CStr::from_ptr(address).to_str()? };
        let taddr = TransparentReceiver::from(TransparentAddress::decode(&network, addr)?);
        let target = transparent_target_height(&db_data)?;
        // The zero-confirmation allowance applies only to a shielding transaction's inputs, so the
        // outputs are read for one, which counts every output, mined or not.
        let amount = db_data
            .get_spendable_transparent_outputs(
                &taddr,
                target,
                wallet::ConfirmationsPolicy::new_symmetrical(NonZeroU32::MIN, true),
                SpendPurpose::Shielding,
                CoinbaseFilter::AllTransparentOutputs,
                LockFilter::Policy(&LockedInputPolicy::Exclude),
            )
            .map_err(|e| anyhow!("Error while fetching total transparent balance: {}", e))?
            .iter()
            .map(|utxo| utxo.value())
            .sum::<Option<Zatoshis>>()
            .ok_or_else(|| anyhow!("Balance overflowed MAX_MONEY."))?;

        Ok(ZatBalance::from(amount).into())
    });
    unwrap_exc_or(res, -1)
}

/// Returns the balance for `account`, including all UTXOs that we know about.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_total_transparent_balance_for_account(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let target = transparent_target_height(&db_data)?;
        let confirmations_policy =
            wallet::ConfirmationsPolicy::new_symmetrical(NonZeroU32::MIN, true);
        let balances = db_data
            .get_transparent_balances(account_uuid, target, confirmations_policy)
            .map_err(|e| {
                anyhow!(
                    "Error while fetching transparent balances for {:?}: {}",
                    account_uuid,
                    e,
                )
            })?;
        // Post-quantum coins are not part of the transparent balance.
        let amount = balances
            .iter()
            .filter(|(receiver, _)| receiver.is_legacy())
            .map(|(_, (_, balance))| balance.total())
            .sum::<Option<Zatoshis>>()
            .ok_or_else(|| anyhow!("Balance overflowed MAX_MONEY."))?;

        Ok(amount.into_u64() as i64)
    });
    unwrap_exc_or(res, -1)
}

/// Decodes a wallet-database pool code (`zcash_client_sqlite`'s `pool_code`) into its shielded
/// protocol. Transparent (0) has no shielded protocol and yields `None`, as does any code the
/// wallet database does not use.
fn parse_protocol(code: u32) -> Option<ShieldedPool> {
    match code {
        2 => Some(ShieldedPool::Sapling),
        3 => Some(ShieldedPool::Orchard),
        4 => Some(ShieldedPool::Ironwood),
        _ => None,
    }
}

/// Returns the memo for a note by copying the corresponding bytes to the received
/// pointer in `memo_bytes_ret`.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `txid_bytes` must be non-null and valid for reads for 32 bytes, and it must have an alignment
///   of `1`.
/// - `memo_bytes_ret` must be non-null and must point to an allocated 512-byte region of memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_memo(
    db_data: *const u8,
    db_data_len: usize,
    txid_bytes: *const u8,
    output_pool: u32,
    output_index: u16,
    memo_bytes_ret: *mut u8,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let txid_bytes = unsafe { slice::from_raw_parts(txid_bytes, 32) };
        let txid = TxId::read(txid_bytes)?;

        let protocol = parse_protocol(output_pool).ok_or(anyhow!(
            "Shielded protocol not recognized for code: {}",
            output_pool
        ))?;

        let memo_bytes = db_data
            .get_memo(NoteId::new(txid, protocol, output_index))
            .map_err(|e| anyhow!("An error occurred retrieving the memo: {}", e))
            .and_then(|memo| memo.ok_or(anyhow!("Memo not available")))
            .map(|memo| memo.encode())?;

        unsafe { memo_bytes_ret.copy_from(memo_bytes.as_slice().as_ptr(), 512) };
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

#[unsafe(no_mangle)]
/// Returns a ZIP-32 signature of the given seed bytes.
///
/// # Safety
/// - `seed` must be non-null and valid for reads for `seed_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be at least 32 no larger than `252`. See the safety documentation
///   of pointer::offset.
// - `signature_bytes_ret` must be non-null and must point to an allocated 32-byte region of memory.
pub unsafe extern "C" fn zcashlc_seed_fingerprint(
    seed: *const u8,
    seed_len: usize,
    signature_bytes_ret: *mut u8,
) -> bool {
    let res = catch_panic(|| {
        if !(32..=252).contains(&seed_len) {
            return Err(anyhow!("Seed must be between 32 and 252 bytes long"));
        }

        let seed = Secret::new((unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec());

        use secrecy::ExposeSecret;

        let signature = match SeedFingerprint::from_seed(seed.expose_secret()) {
            Some(fp) => fp,

            None => return Err(anyhow!("Could not create fingerprint")),
        };

        unsafe { signature_bytes_ret.copy_from(signature.to_bytes().as_ptr(), 32) }

        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Rewinds the data database to at most the given height.
///
/// If the requested height is greater than or equal to the height of the last scanned block, this
/// function sets the `safe_rewind_ret` output parameter to `-1` and does nothing else.
///
/// This procedure returns the height to which the database was actually rewound, or `-1` if no
/// rewind was performed.
///
/// If the requested rewind could not be performed, but a rewind to a different (greater) height
/// would be valid, the `safe_rewind_ret` output parameter will be set to that value on completion;
/// otherwise, it will be set to `-1`.
///
/// # Safety
///
/// - `safe_rewind_ret` must be non-null, aligned, and valid for writing an `int64_t`.
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_rewind_to_height(
    db_data: *const u8,
    db_data_len: usize,
    height: u32,
    network_id: u32,
    safe_rewind_ret: *mut i64,
) -> i64 {
    unsafe {
        *safe_rewind_ret = -1;
    }
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let height = BlockHeight::from(height);
        let result_height = db_data.truncate_to_height(height);

        result_height.map_or_else(
            |err| match err {
                SqliteClientError::RequestedRewindInvalid {
                    safe_rewind_height: Some(h),
                    ..
                } => {
                    unsafe { *safe_rewind_ret = u32::from(h).into() };
                    Ok(-1)
                }
                other => Err(anyhow!(
                    "Error while rewinding data DB to height {}: {}",
                    height,
                    other
                )),
            },
            |h| Ok(u32::from(h).into()),
        )
    });
    unwrap_exc_or(res, -1)
}

/// Truncates the data database to the specified chain state.
///
/// In contrast to [`zcashlc_rewind_to_height`], this function allows the caller to truncate the
/// wallet database to a precise height by providing additional chain state information needed for
/// note commitment tree maintenance after the truncation.
///
/// The `chain_state` parameter is a protobuf-encoded `TreeState` value representing the chain
/// state at the height to which the database should be truncated.
///
/// Returns `true` if the truncation succeeded, or `false` if an error occurred. When `false` is
/// returned, the caller should check for errors.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `chain_state` must be non-null and valid for reads for `chain_state_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a protobuf-encoded `TreeState` value.
/// - The memory referenced by `chain_state` must not be mutated for the duration of the function
///   call.
/// - The total size `chain_state_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_truncate_to_chain_state(
    db_data: *const u8,
    db_data_len: usize,
    chain_state: *const u8,
    chain_state_len: usize,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let chain_state =
            TreeState::decode(unsafe { slice::from_raw_parts(chain_state, chain_state_len) })
                .map_err(|e| anyhow!("Invalid TreeState: {}", e))?
                .to_chain_state()?;

        db_data
            .truncate_to_chain_state(chain_state)
            .map_err(|e| anyhow!("Error while truncating to chain state: {}", e))?;

        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Adds a sequence of Sapling subtree roots to the data store.
///
/// Returns true if the subtrees could be stored, false otherwise. When false is returned,
/// caller should check for errors.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `roots` must be non-null and initialized.
/// - The memory referenced by `roots` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_put_sapling_subtree_roots(
    db_data: *const u8,
    db_data_len: usize,
    start_index: u64,
    roots: *const ffi::SubtreeRoots,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let roots = unsafe { roots.as_ref().unwrap() };
        let roots_slice: &[ffi::SubtreeRoot] =
            unsafe { slice::from_raw_parts(roots.ptr, roots.len) };

        let roots = roots_slice
            .iter()
            .map(|r| {
                let root_hash_bytes =
                    unsafe { slice::from_raw_parts(r.root_hash_ptr, r.root_hash_ptr_len) };
                let root_hash = HashSer::read(root_hash_bytes)?;

                Ok(CommitmentTreeRoot::from_parts(
                    BlockHeight::from_u32(r.completing_block_height),
                    root_hash,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        db_data
            .put_sapling_subtree_roots(start_index, &roots)
            .map(|()| true)
            .map_err(|e| anyhow!("Error while storing Sapling subtree roots: {}", e))
    });
    unwrap_exc_or(res, false)
}

/// Adds a sequence of Orchard subtree roots to the data store.
///
/// Returns true if the subtrees could be stored, false otherwise. When false is returned,
/// caller should check for errors.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `roots` must be non-null and initialized.
/// - The memory referenced by `roots` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_put_orchard_subtree_roots(
    db_data: *const u8,
    db_data_len: usize,
    start_index: u64,
    roots: *const ffi::SubtreeRoots,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let roots = unsafe { roots.as_ref().unwrap() };
        let roots_slice: &[ffi::SubtreeRoot] =
            unsafe { slice::from_raw_parts(roots.ptr, roots.len) };

        let roots = roots_slice
            .iter()
            .map(|r| {
                let root_hash_bytes =
                    unsafe { slice::from_raw_parts(r.root_hash_ptr, r.root_hash_ptr_len) };
                let root_hash = HashSer::read(root_hash_bytes)?;

                Ok(CommitmentTreeRoot::from_parts(
                    BlockHeight::from_u32(r.completing_block_height),
                    root_hash,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        db_data
            .put_orchard_subtree_roots(start_index, &roots)
            .map(|()| true)
            .map_err(|e| anyhow!("Error while storing Orchard subtree roots: {}", e))
    });
    unwrap_exc_or(res, false)
}

/// Adds a sequence of Ironwood subtree roots to the data store.
///
/// Ironwood is Orchard note-version V3 and shares Orchard's commitment-tree machinery, so the roots
/// are Orchard-shaped; they are tracked in a dedicated Ironwood commitment tree.
///
/// Returns true if the subtrees could be stored, false otherwise. When false is returned,
/// caller should check for errors.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `roots` must be non-null and initialized.
/// - The memory referenced by `roots` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_put_ironwood_subtree_roots(
    db_data: *const u8,
    db_data_len: usize,
    start_index: u64,
    roots: *const ffi::SubtreeRoots,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let roots = unsafe { roots.as_ref().unwrap() };
        let roots_slice: &[ffi::SubtreeRoot] =
            unsafe { slice::from_raw_parts(roots.ptr, roots.len) };

        let roots = roots_slice
            .iter()
            .map(|r| {
                let root_hash_bytes =
                    unsafe { slice::from_raw_parts(r.root_hash_ptr, r.root_hash_ptr_len) };
                let root_hash = HashSer::read(root_hash_bytes)?;

                Ok(CommitmentTreeRoot::from_parts(
                    BlockHeight::from_u32(r.completing_block_height),
                    root_hash,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        db_data
            .put_ironwood_subtree_roots(start_index, &roots)
            .map(|()| true)
            .map_err(|e| anyhow!("Error while storing Ironwood subtree roots: {}", e))
    });
    unwrap_exc_or(res, false)
}

/// Updates the wallet's view of the blockchain.
///
/// This method is used to provide the wallet with information about the state of the blockchain,
/// and detect any previously scanned data that needs to be re-validated before proceeding with
/// scanning. It should be called at wallet startup prior to calling `zcashlc_suggest_scan_ranges`
/// in order to provide the wallet with the information it needs to correctly prioritize scanning
/// operations.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_update_chain_tip(
    db_data: *const u8,
    db_data_len: usize,
    height: i32,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let height = BlockHeight::try_from(height)?;

        db_data
            .update_chain_tip(height)
            .map(|_| true)
            .map_err(|e| anyhow!("Error while updating chain tip to height {}: {}", height, e))
    });
    unwrap_exc_or(res, false)
}

/// Returns the height to which the wallet has been fully scanned.
///
/// This is the height for which the wallet has fully trial-decrypted this and all
/// preceding blocks above the wallet's birthday height.
///
/// Returns a non-negative block height, -1 if empty, or -2 if an error occurred.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_fully_scanned_height(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        match db_data.block_fully_scanned() {
            Ok(Some(metadata)) => Ok(i64::from(u32::from(metadata.block_height()))),
            Ok(None) => Ok(-1),
            Err(e) => Err(anyhow!(
                "Failed to read block metadata from WalletDb: {:?}",
                e
            )),
        }
    });

    unwrap_exc_or(res, -2)
}

/// Returns the maximum height that the wallet has scanned.
///
/// If the wallet is fully synced, this will be equivalent to `zcashlc_block_fully_scanned`;
/// otherwise the maximal scanned height is likely to be greater than the fully scanned
/// height due to the fact that out-of-order scanning can leave gaps.
///
/// Returns a non-negative block height, -1 if empty, or -2 if an error occurred.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_max_scanned_height(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        match db_data.block_max_scanned() {
            Ok(Some(metadata)) => Ok(i64::from(u32::from(metadata.block_height()))),
            Ok(None) => Ok(-1),
            Err(e) => Err(anyhow!(
                "Failed to read block metadata from WalletDb: {:?}",
                e
            )),
        }
    });

    unwrap_exc_or(res, -2)
}

/// Returns the account balances and sync status given the specified minimum number of
/// confirmations.
///
/// Returns `fully_scanned_height = -1` if the wallet has no balance data available.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the
///   function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_wallet_summary`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_wallet_summary(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> *mut ffi::WalletSummary {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;

        match db_data
            .get_wallet_summary(confirmations_policy)
            .map_err(|e| anyhow!("Error while fetching wallet summary: {}", e))?
        {
            Some(summary) => ffi::WalletSummary::some(summary),
            None => Ok(ffi::WalletSummary::none()),
        }
    });
    unwrap_exc_or_null(res)
}

// The priority codes below mirror the raw values of `ScanRange.Priority` in
// `Sources/ZODLSwiftWalletSDK/Model/ScanRange.swift`, which stops on a code it does not know, so
// they must change together with it.
const SCAN_PRIORITY_IGNORED: u8 = 0;
const SCAN_PRIORITY_SCANNED: u8 = 10;
const SCAN_PRIORITY_HISTORIC: u8 = 20;
const SCAN_PRIORITY_OPEN_ADJACENT: u8 = 30;
const SCAN_PRIORITY_FOUND_NOTE: u8 = 40;
const SCAN_PRIORITY_CHAIN_TIP: u8 = 50;
const SCAN_PRIORITY_VERIFY: u8 = 60;

// The priority code of a suggested scan range, as the Swift layer's `ScanRange.Priority` reads
// it. That type stops on a code it does not know, so `Anchor`, which the wallet gives the queued
// ranges of the chain-tip pruning window and orders between `ChainTip` and `Verify`, takes the
// `ChainTip` code. The Swift layer only logs the code and scans ranges in the order returned.
fn scan_priority_code(priority: ScanPriority) -> u8 {
    match priority {
        ScanPriority::Ignored => SCAN_PRIORITY_IGNORED,
        ScanPriority::Scanned => SCAN_PRIORITY_SCANNED,
        ScanPriority::Historic => SCAN_PRIORITY_HISTORIC,
        ScanPriority::OpenAdjacent => SCAN_PRIORITY_OPEN_ADJACENT,
        ScanPriority::FoundNote => SCAN_PRIORITY_FOUND_NOTE,
        ScanPriority::ChainTip | ScanPriority::Anchor => SCAN_PRIORITY_CHAIN_TIP,
        ScanPriority::Verify => SCAN_PRIORITY_VERIFY,
    }
}

/// Returns a list of suggested scan ranges based upon the current wallet state.
///
/// This method should only be used in cases where the `CompactBlock` data that will be
/// made available to `zcashlc_scan_blocks` for the requested block ranges includes note
/// commitment tree size information for each block; or else the scan is likely to fail if
/// notes belonging to the wallet are detected.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the
///   function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_scan_ranges`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_suggest_scan_ranges(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) -> *mut ffi::ScanRanges {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let ranges = db_data
            .suggest_scan_ranges()
            .map_err(|e| anyhow!("Error while fetching suggested scan ranges: {}", e))?;

        let ffi_ranges = ranges
            .into_iter()
            .map(|scan_range| ffi::ScanRange {
                start: u32::from(scan_range.block_range().start) as i32,
                end: u32::from(scan_range.block_range().end) as i32,
                priority: scan_priority_code(scan_range.priority()),
            })
            .collect::<Vec<_>>();

        Ok(ffi::ScanRanges::ptr_from_vec(ffi_ranges))
    });
    unwrap_exc_or_null(res)
}

/// The stable prefix the Swift layer reads as "rewind and rescan" (see `ScanAction`).
///
/// Swift cannot classify a scan failure from its text without drifting from upstream, which
/// already knows which `ScanError` variants are continuity failures, so the classification is
/// made here and carried at the very start of the message.
const SCAN_CONTINUITY_PREFIX: &str = "SCAN_CONTINUITY";

/// Builds the error `zcashlc_scan_blocks` reports, marking continuity failures with
/// [`SCAN_CONTINUITY_PREFIX`].
fn scan_blocks_error<E: std::fmt::Display, B: std::fmt::Display>(
    e: zcash_client_backend::data_api::chain::error::Error<E, B>,
) -> anyhow::Error {
    use zcash_client_backend::data_api::chain::error::Error as ChainError;

    match e {
        ChainError::Scan(ref scan_error) if scan_error.is_continuity_error() => {
            anyhow!("{SCAN_CONTINUITY_PREFIX}: Error while scanning blocks: {e}")
        }
        e => anyhow!("Error while scanning blocks: {}", e),
    }
}

/// Scans new blocks added to the cache for any transactions received by the tracked
/// accounts, while checking that they form a valid chan.
///
/// This function is built on the core assumption that the information provided in the
/// block cache is more likely to be accurate than the previously-scanned information.
/// This follows from the design (and trust) assumption that the `lightwalletd` server
/// provides accurate block information as of the time it was requested.
///
/// This function **assumes** that the caller is handling rollbacks.
///
/// For brand-new light client databases, this function starts scanning from the Sapling
/// activation height. This height can be fast-forwarded to a more recent block by calling
/// [`zcashlc_init_blocks_table`] before this function.
///
/// Scanned blocks are required to be height-sequential. If a block is missing from the
/// cache, an error will be signalled.
///
/// # Safety
///
/// - `fs_block_db_root` must be non-null and valid for reads for `fs_block_db_root_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `fs_block_db_root` must not be mutated for the duration of the function call.
/// - The total size `fs_block_db_root_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_scan_blocks(
    fs_block_cache_root: *const u8,
    fs_block_cache_root_len: usize,
    db_data: *const u8,
    db_data_len: usize,
    from_height: i32,
    from_state: *const u8,
    from_state_len: usize,
    scan_limit: u32,
    network_id: u32,
) -> *mut ffi::ScanSummary {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let block_db = block_db(fs_block_cache_root, fs_block_cache_root_len)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let from_height = BlockHeight::try_from(from_height)?;
        let from_state =
            TreeState::decode(unsafe { slice::from_raw_parts(from_state, from_state_len) })
                .map_err(|e| anyhow!("Invalid TreeState: {}", e))?
                .to_chain_state()?;
        let limit = usize::try_from(scan_limit)?;
        match scan_cached_blocks(
            &network,
            &block_db,
            &mut db_data,
            from_height,
            &from_state,
            limit,
        ) {
            Ok(scan_summary) => Ok(ffi::ScanSummary::new(scan_summary)),
            Err(e) => Err(scan_blocks_error(e)),
        }
    });
    unwrap_exc_or_null(res)
}

/// Inserts a UTXO into the wallet database.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `txid_bytes` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `txid_bytes_len` must not be mutated for the duration of the function call.
/// - The total size `txid_bytes_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `script_bytes` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `script_bytes_len` must not be mutated for the duration of the function call.
/// - The total size `script_bytes_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_put_utxo(
    db_data: *const u8,
    db_data_len: usize,
    txid_bytes: *const u8,
    txid_bytes_len: usize,
    index: i32,
    script_bytes: *const u8,
    script_bytes_len: usize,
    value: i64,
    height: i32,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let txid_bytes = unsafe { slice::from_raw_parts(txid_bytes, txid_bytes_len) };
        let mut txid = [0u8; 32];
        txid.copy_from_slice(txid_bytes);

        let script_bytes = unsafe { slice::from_raw_parts(script_bytes, script_bytes_len) };
        let script_pubkey = transparent::address::Script(script::Code(script_bytes.to_vec()));

        // The ironwood-era API adds optional recipient/funding attribution
        // params — `None` defers to the store's own address→account resolution
        // (the pre-existing behavior of this ingest path).
        let recipient_account = None;
        let key_scope = None;
        let funding_account = None;
        let output = WalletTransparentOutput::from_parts(
            OutPoint::new(txid, index as u32),
            TxOut::new(
                Zatoshis::from_nonnegative_i64(value).map_err(|_| anyhow!("Invalid UTXO value"))?,
                script_pubkey,
            ),
            Some(BlockHeight::from(height as u32)),
            recipient_account,
            key_scope,
            funding_account,
        )
        .ok_or_else(|| {
            anyhow!(
                "{:?} is not a valid P2PKH or P2SH script_pubkey",
                script_bytes
            )
        })?;
        match db_data.put_received_transparent_utxo(&output) {
            Ok(_) => Ok(true),
            Err(e) => Err(anyhow!("Error while inserting UTXO: {}", e)),
        }
    });
    unwrap_exc_or(res, false)
}

/// Result of [`zcashlc_put_pq_utxo`]: the reply is a post-quantum coin that answers the query, and
/// it is stored.
pub const PQ_UTXO_STORED: i32 = 0;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because the coin is mined below the
/// height the query starts at. Nothing is stored.
pub const PQ_UTXO_REJECTED_BELOW_START_HEIGHT: i32 = 1;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because it carries post-quantum output
/// data and also a script. Nothing is stored.
pub const PQ_UTXO_REJECTED_SCRIPT: i32 = 2;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because its post-quantum output is not
/// of format 0. Nothing is stored.
pub const PQ_UTXO_REJECTED_UNKNOWN_FORMAT: i32 = 3;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because the coin pays a receiver the
/// query did not ask about, as a coin without post-quantum output data does. Nothing is stored.
pub const PQ_UTXO_REJECTED_UNREQUESTED_RECIPIENT: i32 = 4;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because its address is not the
/// canonical lookup address of the receiver the coin pays. Nothing is stored.
pub const PQ_UTXO_REJECTED_ADDRESS_MISMATCH: i32 = 5;

/// Result of [`zcashlc_put_pq_utxo`]: the reply is refused, because a field holds no valid value: a
/// height, transaction id, output index, value, scheme or commitment out of range. Nothing is
/// stored.
pub const PQ_UTXO_REJECTED_MALFORMED: i32 = 6;

/// Result of [`zcashlc_put_pq_utxo`]: the call failed, and the last error is set. Nothing is stored.
pub const PQ_UTXO_FAILED: i32 = -1;

/// Returns the query for the unspent coins of the post-quantum receivers that an account watches,
/// as librustzcash's own sync asks for them: an encoded lightwalletd `GetAddressUtxosArg` that
/// names the lookup address of each post-quantum receiver the wallet watches for the account
/// (change and standalone receivers included, legacy receivers left out) and starts at the later
/// of the account's birthday and NU8 activation, since no post-quantum coin can exist before NU8.
///
/// Ask it only of a server that advertises `LightdInfo.pq_transparent_support`, and pass each reply
/// to [`zcashlc_put_pq_utxo`] with the request as sent. Storing a coin can make the wallet watch
/// more receivers, so call this again after the replies are stored, and ask about the receivers
/// not asked about yet in this pass, from the same start, until none is new.
///
/// Returns a slice with a null `ptr` when there is nothing to ask: NU8 does not activate on the
/// network, or the account watches no post-quantum receiver. Returns null on error, with the last
/// error set: the wallet cannot be read or does not know the account.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_free_boxed_slice`](ffi::zcashlc_free_boxed_slice) to free the memory associated
///   with the returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_pq_utxo_query(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let account = account_uuid_from_bytes(account_uuid_bytes)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        match pq_utxo::plan_for_account(&network, &db_data, account)? {
            pq_utxo::PqCoinPlan::Query(query) => Ok(ffi::BoxedSlice::some(
                query.to_request(&network).encode_to_vec(),
            )),
            pq_utxo::PqCoinPlan::NoQuery(_) => Ok(ffi::BoxedSlice::none()),
        }
    });
    unwrap_exc_or_null(res)
}

/// Checks a server's reply to a query for post-quantum coins and stores the coin it reports for an
/// account, as librustzcash's own sync does.
///
/// `query` is the encoded `GetAddressUtxosArg` the caller sent, which [`zcashlc_pq_utxo_query`]
/// returned, or that request with fewer of its addresses. `reply` is one encoded
/// `GetAddressUtxosReply` of the server's answer. The reply is refused, and nothing is stored,
/// unless the coin is mined at or above the query's start, carries post-quantum output data of
/// format 0 and no script, pays a receiver the query names, and the reply names that receiver's
/// canonical lookup address. A refused reply means that the server misbehaves.
///
/// Returns [`PQ_UTXO_STORED`] when the coin is stored, one of the `PQ_UTXO_REJECTED_*` codes when the
/// reply is refused, and [`PQ_UTXO_FAILED`] on error, with the last error set: `query` or `reply`
/// is not an encoding of its message, an address of `query` is not the lookup address of a
/// post-quantum receiver, or the wallet fails to store the coin, as it does for a receiver it does
/// not know.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `query` must be valid for reads for `query_len` bytes, and it must have an alignment of `1`;
///   it may be null when `query_len` is zero. The same holds for `reply` and `reply_len`.
/// - The memory referenced by `query` and `reply` must not be mutated for the duration of the
///   function call.
/// - The total sizes `query_len` and `reply_len` must be no larger than `isize::MAX`. See the
///   safety documentation of pointer::offset.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // the wallet and account, then the query and the reply
pub unsafe extern "C" fn zcashlc_put_pq_utxo(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    query: *const u8,
    query_len: usize,
    reply: *const u8,
    reply_len: usize,
) -> i32 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let account = account_uuid_from_bytes(account_uuid_bytes)?;
        let query: &[u8] = if query_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(query, query_len) }
        };
        let reply: &[u8] = if reply_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(reply, reply_len) }
        };
        // Both are read before the wallet is opened, so that a caller's mistake touches nothing.
        let query = pq_utxo::read_query(&network, query)?;
        let reply = pq_utxo::read_reply(reply)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        match pq_utxo::store(&network, &mut db_data, account, &query, reply) {
            Ok(()) => Ok(PQ_UTXO_STORED),
            Err(pq_utxo::StoreError::Rejected(rejection)) => Ok(pq_utxo_rejected(rejection)),
            Err(pq_utxo::StoreError::Wallet(e)) => Err(anyhow::Error::from(e)),
        }
    });
    unwrap_exc_or(res, PQ_UTXO_FAILED)
}

/// The result code of [`zcashlc_put_pq_utxo`] for a reply refused for `rejection`.
fn pq_utxo_rejected(rejection: pq_utxo::Rejection) -> i32 {
    match rejection {
        pq_utxo::Rejection::BelowStartHeight => PQ_UTXO_REJECTED_BELOW_START_HEIGHT,
        pq_utxo::Rejection::PqCoinWithScript => PQ_UTXO_REJECTED_SCRIPT,
        pq_utxo::Rejection::UnknownFormat => PQ_UTXO_REJECTED_UNKNOWN_FORMAT,
        pq_utxo::Rejection::UnrequestedRecipient => PQ_UTXO_REJECTED_UNREQUESTED_RECIPIENT,
        pq_utxo::Rejection::AddressMismatch => PQ_UTXO_REJECTED_ADDRESS_MISMATCH,
        pq_utxo::Rejection::Malformed => PQ_UTXO_REJECTED_MALFORMED,
    }
}

//
// FsBlock Interfaces
//

/// # Safety
/// Initializes the `FsBlockDb` sqlite database. Does nothing if already created
///
/// Returns true when successful, false otherwise. When false is returned caller
/// should check for errors.
/// - `fs_block_db_root` must be non-null and valid for reads for `fs_block_db_root_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `fs_block_db_root` must not be mutated for the duration of the function call.
/// - The total size `fs_block_db_root_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_init_block_metadata_db(
    fs_block_db_root: *const u8,
    fs_block_db_root_len: usize,
) -> bool {
    let res = catch_panic(|| {
        let mut block_db = block_db(fs_block_db_root, fs_block_db_root_len)?;

        match init_blockmeta_db(&mut block_db) {
            Ok(()) => Ok(true),
            Err(e) => Err(anyhow!("Error while initializing block metadata DB: {}", e)),
        }
    });
    unwrap_exc_or(res, false)
}

/// Writes the blocks provided in `blocks_meta` into the `BlockMeta` database
///
/// Returns true if the `blocks_meta` could be stored into the `FsBlockDb`. False
/// otherwise.
///
/// When false is returned caller should check for errors.
///
/// # Safety
///
/// - `fs_block_db_root` must be non-null and valid for reads for `fs_block_db_root_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `fs_block_db_root` must not be mutated for the duration of the function call.
/// - The total size `fs_block_db_root_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Block metadata represented in `blocks_meta` must be non-null. Caller must guarantee that the
///   memory reference by this pointer is not freed up, dereferenced or invalidated while this
///   function is invoked.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_write_block_metadata(
    fs_block_db_root: *const u8,
    fs_block_db_root_len: usize,
    blocks_meta: *mut ffi::BlocksMeta,
) -> bool {
    let res = catch_panic(|| {
        let block_db = block_db(fs_block_db_root, fs_block_db_root_len)?;

        let blocks_meta: Box<ffi::BlocksMeta> = unsafe { Box::from_raw(blocks_meta) };

        let blocks_metadata_slice: &mut [ffi::BlockMeta] =
            unsafe { slice::from_raw_parts_mut(blocks_meta.ptr, blocks_meta.len) };

        let mut blocks = Vec::with_capacity(blocks_metadata_slice.len());

        for b in blocks_metadata_slice {
            let block_hash_bytes =
                unsafe { slice::from_raw_parts(b.block_hash_ptr, b.block_hash_ptr_len) };
            let mut hash = [0u8; 32];
            hash.copy_from_slice(block_hash_bytes);

            blocks.push(BlockMeta {
                height: BlockHeight::from_u32(b.height),
                block_hash: BlockHash(hash),
                block_time: b.block_time,
                sapling_outputs_count: b.sapling_outputs_count,
                orchard_actions_count: b.orchard_actions_count,
            });
        }

        match block_db.write_block_metadata(&blocks) {
            Ok(()) => Ok(true),
            Err(e) => Err(anyhow!(
                "Failed to write block metadata to FsBlockDb: {:?}",
                e
            )),
        }
    });
    unwrap_exc_or(res, false)
}

/// Rewinds the data database to the given height.
///
/// If the requested height is greater than or equal to the height of the last scanned
/// block, this function does nothing.
///
/// # Safety
///
/// - `fs_block_db_root` must be non-null and valid for reads for `fs_block_db_root_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `fs_block_db_root` must not be mutated for the duration of the function call.
/// - The total size `fs_block_db_root_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_rewind_fs_block_cache_to_height(
    fs_block_db_root: *const u8,
    fs_block_db_root_len: usize,
    height: i32,
) -> bool {
    let res = catch_panic(|| {
        let block_db = block_db(fs_block_db_root, fs_block_db_root_len)?;
        let height = BlockHeight::try_from(height)?;
        block_db
            .truncate_to_height(height)
            .map(|_| true)
            .map_err(|e| anyhow!("Error while rewinding data DB to height {}: {}", height, e))
    });
    unwrap_exc_or(res, false)
}

/// Get the latest cached block height in the filesystem block cache
///
/// Returns a non-negative block height, -1 if empty, or -2 if an error occurred.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `tx` must be non-null and valid for reads for `tx_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `tx` must not be mutated for the duration of the function call.
/// - The total size `tx_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_latest_cached_block_height(
    fs_block_db_root: *const u8,
    fs_block_db_root_len: usize,
) -> i32 {
    let res = catch_panic(|| {
        let block_db = block_db(fs_block_db_root, fs_block_db_root_len)?;

        match block_db.get_max_cached_height() {
            Ok(Some(block_height)) => Ok(u32::from(block_height) as i32),
            Ok(None) => Ok(-1),
            Err(e) => Err(anyhow!(
                "Failed to read block metadata from FsBlockDb: {:?}",
                e
            )),
        }
    });

    unwrap_exc_or(res, -2)
}

/// Decrypts whatever parts of the specified transaction it can and stores them in db_data.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `tx` must be non-null and valid for reads for `tx_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `tx` must not be mutated for the duration of the function call.
/// - The total size `tx_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `txid_ret` must be non-null and valid for writes of 32 bytes with an alignment of 1.
///   On successful execution this will contain the txid of the decrypted transaction.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_decrypt_and_store_transaction(
    db_data: *const u8,
    db_data_len: usize,
    tx: *const u8,
    tx_len: usize,
    mined_height: i64,
    network_id: u32,
    txid_ret: *mut u8,
) -> i32 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let tx_bytes = unsafe { slice::from_raw_parts(tx, tx_len) };

        // The consensus branch ID passed in here does not matter:
        // - v4 and below cache it internally, but all we do with this transaction while
        //   it is in memory is decryption, serialization, and calculating the txid, none
        //   of which use the consensus branch ID.
        // - v5 and above transactions ignore the argument, and parse the correct value
        //   from their encoding.
        let tx = Transaction::read(tx_bytes, BranchId::Sapling)?;

        // Following the conventions of the `zcashd` `getrawtransaction` RPC method,
        // negative values (specifically -1) indicate that the transaction may have been
        // mined, but in a fork of the chain rather than the main chain, whereas a value
        // of zero indicates that the transaction is in the mempool. We do not distinguish
        // between these in `librustzcash`, and so both cases are mapped to `None`,
        // indicating that the mined height of the transaction is simply unknown.
        let mined_height = if mined_height > 0 {
            let h = u32::try_from(mined_height)
                .map_err(|e| anyhow!("Block height outside valid range: {}", e))?;
            Some(h.into())
        } else {
            // We do not provide a mined height to `decrypt_and_store_transaction` for either
            // transactions in the mempool or for transactions that have been mined on a fork
            // but not in the main chain.
            None
        };

        match decrypt_and_store_transaction(&network, &mut db_data, &tx, mined_height) {
            Ok(()) => {
                unsafe { txid_ret.copy_from(tx.txid().as_ref().as_ptr(), 32) };
                Ok(1)
            }
            Err(e) => Err(anyhow!("Error while decrypting transaction: {}", e)),
        }
    });
    unwrap_exc_or(res, -1)
}

/// Checks whether a raw transaction can be valid in the next block, so that nothing is submitted
/// that no block can include.
///
/// A block accepts only a transaction built for the consensus branch its own height is under, and
/// only one that has not expired by then. A transaction the wallet created before a network upgrade
/// and has not sent yet can fail either test by the time it goes out. The next block is judged at
/// one past the higher of the wallet's chain tip and `submission_server_height`, the latest block
/// height of the server the transaction is about to be submitted to, which the caller reads on the
/// connection it submits over, just before it calls this: the wallet lags every block it has not
/// synced yet, and the server may lag the wallet. A wallet that has no chain tip yet is judged by
/// the server's height alone.
///
/// The transaction is parsed with `Transaction::read(tx, BranchId::for_height(params, next))`.
/// Only a v5 or later encoding commits to its consensus branch, so only for such a transaction is
/// the branch it carries compared with the next block's. Earlier encodings carry none, and just
/// their expiry height is judged. These validity checks apply at every height.
///
/// The wallet database is opened read-only and nothing is written to it.
///
/// Returns:
/// - 0 if the transaction can be valid in the next block.
/// - 1 if it is built for another consensus branch than the next block is under.
/// - 2 if it has expired by the next block.
/// - -1 on error, with the last error set: `submission_server_height` is negative or no block
///   height (the caller could not read it, which fails closed), no block can follow it, the
///   network is unknown, the wallet database does not exist or cannot be read, or the bytes are no
///   transaction. The caller must not submit the transaction.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `tx` must be valid for reads for `tx_len` bytes, and it must have an alignment of `1`. It may
///   be null when `tx_len` is 0, which is a transaction that cannot be parsed.
/// - The memory referenced by `tx` must not be mutated for the duration of the function call.
/// - The total size `tx_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_check_transaction_submittable(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    tx: *const u8,
    tx_len: usize,
    submission_server_height: i64,
) -> i32 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        // Validated before the wallet is opened: a height that is not one fails closed, whatever the
        // transaction is.
        let server_height = migration::known_submission_server_height(submission_server_height)?;

        let db_path = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(db_data, db_data_len)
        }));
        require_wallet_db(db_path, "checking whether a transaction can be submitted")?;
        let wallet = unsafe { wallet_db_read_only(system_rng(), db_data, db_data_len, network)? };
        // A wallet that has not synced has no tip, and then the server's height alone decides.
        let tip = migration::known_chain_tip(&wallet)?.unwrap_or(server_height);
        let next_height = migration::submission_target(tip, server_height)?;

        let tx_bytes: &[u8] = if tx_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(tx, tx_len) }
        };
        // The consensus branch ID passed in matters only to a transaction that does not encode one:
        // v4 and below attach it to the parsed value. A v5 or later transaction ignores the
        // argument and parses the value from its encoding.
        let tx = Transaction::read(tx_bytes, BranchId::for_height(&network, next_height))?;
        let encoded_branch = match tx.version() {
            TxVersion::Sprout(_) | TxVersion::V3 | TxVersion::V4 => None,
            _ => Some(u32::from(tx.consensus_branch_id())),
        };

        match check_submittable(&network, encoded_branch, tx.expiry_height(), next_height) {
            Ok(()) => Ok(0),
            Err(SubmissionRefusal::WrongBranch) => Ok(1),
            Err(SubmissionRefusal::Expired) => Ok(2),
        }
    });
    unwrap_exc_or(res, -1)
}

/// The `key_source` tag the platform layers stamp on a Ledger import, compared case-
/// insensitively. It is the only account-level signal this SDK has that a proposal must be
/// signable by the Ledger Zcash app rather than an in-app or Keystone signer. Mirrored in Swift
/// as `Account.ledgerKeySource`.
pub(crate) const LEDGER_KEY_SOURCE: &str = "ledger";

/// The change-output split policy to build a proposal's change strategy with, for an account
/// whose stored source is `source` (`None` when the account was not found).
///
/// The Ledger Zcash app signs exactly one change output per transaction, and the Ledger engine
/// refuses to build a second one before the first command goes out. A Ledger-tagged account (see
/// [`LEDGER_KEY_SOURCE`]) therefore proposes with [`SplitPolicy::single_output`]. Every other
/// account — no tag, any other tag, or an account this call could not find — keeps the policy
/// [`zip317_helper`] always used before this account-level distinction existed: split change into
/// up to four outputs of at least 0.1 ZEC each, mirroring
/// [`crate::migration_engine::run_sizing`]'s Keystone match exactly up to ASCII case (nothing is
/// trimmed, prefixed, or substring-matched).
pub(crate) fn change_split_policy(source: Option<&AccountSource>) -> SplitPolicy {
    let is_ledger = source
        .and_then(|source| source.key_source())
        .is_some_and(|tag| tag.eq_ignore_ascii_case(LEDGER_KEY_SOURCE));
    if is_ledger {
        SplitPolicy::single_output()
    } else {
        SplitPolicy::with_min_output_value(
            NonZeroUsize::new(4).unwrap(),
            Zatoshis::const_from_u64(1000_0000),
        )
    }
}

fn zip317_helper<DbT>(
    change_memo: Option<MemoBytes>,
    split_policy: SplitPolicy,
) -> (
    MultiOutputChangeStrategy<StandardFeeRule, DbT>,
    GreedyInputSelector<DbT>,
) {
    (
        MultiOutputChangeStrategy::new(
            StandardFeeRule::Zip317,
            change_memo,
            ShieldedPool::Orchard,
            // Rejecting dust is also what makes upstream refuse a post-quantum payment below the
            // post-quantum dust threshold instead of proposing it (pinned in `pool_selection`'s
            // tests).
            DustOutputPolicy::default(),
            split_policy,
        ),
        GreedyInputSelector::new(),
    )
}

/// Select transaction inputs, compute fees, and construct a proposal for a transaction
/// that can then be authorized and made ready for submission to the network with
/// `zcashlc_create_proposed_transaction`.
///
/// The inputs come from the account's shielded funds first. When those do not cover the payment and
/// its fee, the account's post-quantum transparent coins cover the rest, and creating the
/// transaction then needs the account's seed (see [`zcashlc_create_proposed_transactions`]). Legacy
/// transparent funds are never spent: they are shielded first.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an alignment
///   of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `to` must be non-null and must point to a null-terminated UTF-8 string.
/// - `memo` must either be null (indicating an empty memo or a transparent recipient) or point to a
///   512-byte array.
/// - `size_bound`: the caps the proposal is held to below consensus, as
///   [`ffi::FfiTransactionSizeBound`] describes; all `-1` for consensus only. A proposal exceeding
///   it fails as `TransactionTooLarge`.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn zcashlc_propose_transfer(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    to: *const c_char,
    value: i64,
    memo: *const u8,
    network_id: u32,
    confirmations_policy: ffi::ConfirmationsPolicy,
    size_bound: ffi::FfiTransactionSizeBound,
) -> *mut ffi::BoxedSlice {
    const CONTEXT: &str = "propose_transfer";

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let size_bound = size_bound::TransactionSizeBound::try_from(size_bound)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let to = unsafe { CStr::from_ptr(to) }.to_str()?;
        let payments = unsafe { pool_selection::payment_request(to, value, memo, CONTEXT) }?;
        let account = db_data.get_account(account_uuid)?;

        let request = pool_selection::TransferRequest {
            payments,
            spend_policy: pool_selection::user_send_spend_policy(),
            split_policy: change_split_policy(account.as_ref().map(|a| a.source())),
            confirmations_policy: wallet::ConfirmationsPolicy::try_from(confirmations_policy)?,
            size_bound,
        };
        let proposal = pool_selection::propose_transfer(
            &mut db_data,
            &network,
            account_uuid,
            request,
            CONTEXT,
        )?;

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();

        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

/// Selects all spendable transaction inputs, computes fees, and constructs a proposal for a transaction
/// that can then be authorized and made ready for submission to the network with
/// `zcashlc_create_proposed_transaction`.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an alignment
///   of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `to` must be non-null and must point to a null-terminated UTF-8 string.
/// - `memo` must either be null (indicating an empty memo or a transparent recipient) or point to a
///   512-byte array.
/// - `lane`: `UserSendMax` spends from both Sapling and Orchard. `OrchardMigrationSweep` and
///   `SaplingMigrationSweep` are the immediate migration lane's sweeps into Ironwood, each
///   restricted to the spendable notes of its one source pool, so a sweep never draws on the
///   other pool's funds.
/// - `size_bound`: as for [`zcashlc_propose_transfer`], for `UserSendMax` only. It is ignored by
///   both migration sweeps: the migration lane is never bounded.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn zcashlc_propose_send_max_transfer(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    to: *const c_char,
    memo: *const u8,
    mode: ffi::MaxSpendMode,
    confirmations_policy: ffi::ConfirmationsPolicy,
    lane: ffi::SendMaxLane,
    size_bound: ffi::FfiTransactionSizeBound,
) -> *mut ffi::BoxedSlice {
    const CONTEXT: &str = "propose_send_max_transfer";

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let to = unsafe { CStr::from_ptr(to) }.to_str()?;
        let to = pool_selection::recipient(to, CONTEXT)?;
        let memo = unsafe { pool_selection::memo(memo, CONTEXT) }?;
        let mode = pool_selection::max_spend_mode(mode);
        let confirmation_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;

        // UPSTREAM(lrz): send-max cannot spend post-quantum coins: propose_send_max_transfer takes only shielded pools
        let proposal = match lane {
            ffi::SendMaxLane::UserSendMax => {
                let request = send_max::SendMaxRequest {
                    pools: &send_max::SEND_MAX_POOLS,
                    mode,
                    recipient: to,
                    memo,
                    confirmations_policy: confirmation_policy,
                    size_bound: size_bound::TransactionSizeBound::try_from(size_bound)?,
                };

                send_max::propose(&mut db_data, &network, account_uuid, request, CONTEXT)?
            }
            ffi::SendMaxLane::OrchardMigrationSweep => propose_migration_sweep(
                &mut db_data,
                &network,
                account_uuid,
                ShieldedPool::Orchard,
                to,
                memo,
                mode,
                confirmation_policy,
                CONTEXT,
            )?,
            ffi::SendMaxLane::SaplingMigrationSweep => propose_migration_sweep(
                &mut db_data,
                &network,
                account_uuid,
                ShieldedPool::Sapling,
                to,
                memo,
                mode,
                confirmation_policy,
                CONTEXT,
            )?,
        };

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();

        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

/// The immediate migration lane's proposal, behind `zcashlc_propose_send_max_transfer` with
/// `OrchardMigrationSweep` or `SaplingMigrationSweep`.
///
/// The lane sweeps the spendable notes of `source` alone, and must not drag the other pool's value
/// (or value already sitting in Ironwood) along with it. It takes no size bound and no send-max classification.
/// Upstream holds the sweep to the relay limit of ZIP 273
/// ([`MaxTransactionSize::ZIP_273_DEFAULT`]), above which nodes do not relay it, and a sweep over
/// it fails as [`ErrorKind::TransactionTooLarge`], as the user's Send Max does, so the wallet can
/// tell the user why. It is generic only so the synthetic test wallet can drive it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn propose_migration_sweep<DbT, P>(
    db_data: &mut DbT,
    network: &P,
    account_uuid: <DbT as InputSource>::AccountId,
    source: ShieldedPool,
    to: ZcashAddress,
    memo: Option<MemoBytes>,
    mode: MaxSpendMode,
    confirmation_policy: wallet::ConfirmationsPolicy,
    context: &'static str,
) -> Result<send_max::SendMaxProposal<<DbT as InputSource>::NoteRef>, ClassifiedError>
where
    DbT: WalletWrite + InputSource<Error = <DbT as WalletRead>::Error>,
    <DbT as InputSource>::NoteRef: Copy + Eq + Ord + std::fmt::Display,
    <DbT as WalletRead>::Error: std::fmt::Display,
    P: Parameters + Clone,
{
    let locked_input_policy = LockedInputPolicy::Exclude;
    let max_transaction_size = MaxTransactionSize::ZIP_273_DEFAULT;
    let lock_inputs = None;
    let spend_pools: &[ShieldedPool] = &[source];

    propose_send_max_transfer::<_, _, _, Infallible>(
        db_data,
        network,
        account_uuid,
        spend_pools,
        &StandardFeeRule::Zip317,
        to,
        memo,
        mode,
        confirmation_policy,
        &locked_input_policy,
        max_transaction_size,
        lock_inputs,
    )
    .map_err(|e| {
        debug!("{context} failed: {e}");
        match &e {
            WalletError::Proposal(too_large @ ProposalError::TransactionTooLarge { .. }) => {
                ClassifiedError::classify_proposal(context, too_large)
            }
            other => ClassifiedError::classify(context, other),
        }
    })
}

/// Proposes migrating the account's entire Orchard balance into the Ironwood pool.
///
/// Sends the maximum from Orchard to the account's own internal Orchard receiver,
/// with the fee computed so nothing is left over. Fails unless NU6.3 is active at
/// the chain tip. See [`crate::migration_turnstile::propose_orchard_to_ironwood`].
///
/// This is the single-transaction sweep released in 2.8.0-rc.1, NOT the staged migration
/// engine (`zcashlc_migration_*`), which is what migrates a real Orchard balance.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an alignment
///   of `1`.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_propose_orchard_to_ironwood_migration(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    network_id: u32,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let proposal =
            migration_turnstile::propose_orchard_to_ironwood(&mut db_data, &network, account_uuid)?;

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();
        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

/// Select transaction inputs, compute fees, and construct a proposal for a transaction
/// from a ZIP-321 payment URI that can then be authorized and made ready for submission to the
/// network with `zcashlc_create_proposed_transaction`.
///
/// The inputs are selected as for [`zcashlc_propose_transfer`]: shielded funds first, then the
/// account's post-quantum transparent coins.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an alignment
///   of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `payment_uri` must be non-null and must point to a null-terminated UTF-8 string.
/// - `network_id` a u32. 0 for Testnet and 1 for Mainnet
/// - `confirmations_policy` number of trusted/untrusted confirmations of the funds to spend
/// - `use_zip317_fees` `true` to use ZIP-317 fees.
/// - `size_bound`: as for [`zcashlc_propose_transfer`].
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_propose_transfer_from_uri(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    payment_uri: *const c_char,
    network_id: u32,
    confirmations_policy: ffi::ConfirmationsPolicy,
    size_bound: ffi::FfiTransactionSizeBound,
) -> *mut ffi::BoxedSlice {
    const CONTEXT: &str = "propose_transfer_from_uri";

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let size_bound = size_bound::TransactionSizeBound::try_from(size_bound)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;
        let payment_uri_str = unsafe { CStr::from_ptr(payment_uri) }.to_str()?;

        let account = db_data.get_account(account_uuid)?;

        let payments = TransactionRequest::from_uri(payment_uri_str).map_err(|e| {
            debug!("{CONTEXT}: payment URI did not parse: {e:?}");
            ClassifiedError::from_zip321_error(CONTEXT, &e, "the payment URI could not be parsed")
        })?;

        let request = pool_selection::TransferRequest {
            payments,
            spend_policy: pool_selection::user_send_spend_policy(),
            split_policy: change_split_policy(account.as_ref().map(|a| a.source())),
            confirmations_policy: wallet::ConfirmationsPolicy::try_from(confirmations_policy)?,
            size_bound,
        };
        let proposal = pool_selection::propose_transfer(
            &mut db_data,
            &network,
            account_uuid,
            request,
            CONTEXT,
        )?;

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();

        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_branch_id_for_height(height: i32, network_id: u32) -> i32 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let branch: BranchId = BranchId::for_height(&network, BlockHeight::from(height as u32));
        let branch_id: u32 = u32::from(branch);
        Ok(branch_id as i32)
    });
    unwrap_exc_or(res, -1)
}

/// Reports the proof-of-work target spacing era containing `height` on the network `network_id`
/// names: the longest run of heights around it whose blocks share one target spacing. Writes its
/// first height to `start_ret`, the first height after it to `end_ret` (`-1` when no later network
/// upgrade changes the spacing), and the spacing in seconds to `spacing_ret`. Spacing is 150 s
/// before Blossom, 75 s from Blossom and 25 s from NU7, at the network's activation heights,
/// including those registered with [`zcashlc_set_custom_network`].
///
/// Returns `false`, with the last error set and nothing written, for an unknown or unregistered
/// network or a null output pointer.
///
/// # Safety
///
/// - `start_ret` and `spacing_ret` must be null or valid for writing a `u32`; `end_ret` must be
///   null or valid for writing an `i64`.
/// - The three output pointers must not alias one another or overlap: each non-null one becomes
///   a mutable reference for the whole call, so two that refer to the same memory (`start_ret`
///   and `spacing_ret` share a type) are undefined behavior.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_pow_target_spacing_era(
    network_id: u32,
    height: u32,
    start_ret: *mut u32,
    end_ret: *mut i64,
    spacing_ret: *mut u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let start_ret =
            unsafe { start_ret.as_mut() }.ok_or_else(|| anyhow!("start_ret must not be null"))?;
        let end_ret =
            unsafe { end_ret.as_mut() }.ok_or_else(|| anyhow!("end_ret must not be null"))?;
        let spacing_ret = unsafe { spacing_ret.as_mut() }
            .ok_or_else(|| anyhow!("spacing_ret must not be null"))?;
        let era = block_spacing::spacing_era(&network, BlockHeight::from_u32(height));
        *start_ret = u32::from(era.start);
        *end_ret = era.end.map_or(-1, |end| i64::from(u32::from(end)));
        *spacing_ret = era.spacing;
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Writes to `seconds_ret` the target time, in seconds, of the blocks after `from_height` up to
/// and including `to_height`: the sum of their target spacings, negative when `to_height` is
/// below `from_height`. Returns `false`, with the last error set and nothing written, for an
/// unknown or unregistered network or a null `seconds_ret`.
///
/// # Safety
///
/// - `seconds_ret` must be null or valid for writing an `i64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_target_seconds_between(
    network_id: u32,
    from_height: u32,
    to_height: u32,
    seconds_ret: *mut i64,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let seconds_ret = unsafe { seconds_ret.as_mut() }
            .ok_or_else(|| anyhow!("seconds_ret must not be null"))?;
        *seconds_ret = block_spacing::target_seconds_between(
            &network,
            BlockHeight::from_u32(from_height),
            BlockHeight::from_u32(to_height),
        );
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Writes to `height_ret` the height `seconds` of target time reach from `from_height`, counting
/// whole blocks only. For a non-negative `seconds`, the highest height whose blocks after
/// `from_height` take no more than `seconds`. For a negative `seconds`, the lowest height whose
/// blocks up to `from_height` take no more than its magnitude, never below 0. Returns `false`,
/// with the last error set and nothing written, for an unknown or unregistered network or a null
/// `height_ret`.
///
/// # Safety
///
/// - `height_ret` must be null or valid for writing a `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_height_after_target_seconds(
    network_id: u32,
    from_height: u32,
    seconds: i64,
    height_ret: *mut u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let height_ret =
            unsafe { height_ret.as_mut() }.ok_or_else(|| anyhow!("height_ret must not be null"))?;
        *height_ret = u32::from(block_spacing::height_after_target_seconds(
            &network,
            BlockHeight::from_u32(from_height),
            seconds,
        ));
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Writes to `target_height_ret` the target height of a transaction with the default expiry delta
/// that expires at `expiry_height`: 40 blocks before it when NU7 is not active at that target, 120
/// when it is. For an expiry no target produces (the 80 heights from 40 blocks after NU7
/// activation) it writes the earlier candidate, so a derived height is never later than the real
/// target height. Returns `false`, with the last error set and nothing written, for an unknown or
/// unregistered network or a null `target_height_ret`.
///
/// # Safety
///
/// - `target_height_ret` must be null or valid for writing a `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_default_tx_target_height_for_expiry(
    network_id: u32,
    expiry_height: u32,
    target_height_ret: *mut u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let target_height_ret = unsafe { target_height_ret.as_mut() }
            .ok_or_else(|| anyhow!("target_height_ret must not be null"))?;
        *target_height_ret = u32::from(block_spacing::default_tx_target_height_for_expiry(
            &network,
            BlockHeight::from_u32(expiry_height),
        ));
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Frees strings returned by other zcashlc functions.
///
/// # Safety
///
/// - `s` should be a non-null pointer returned as a string by another zcashlc function.
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub unsafe extern "C" fn zcashlc_string_free(s: *mut c_char) {
    if !s.is_null() {
        let s = unsafe { CString::from_raw(s) };
        drop(s);
    }
}

/// Select transaction inputs, compute fees, and construct a proposal for a shielding
/// transaction that can then be authorized and made ready for submission to the network
/// with `zcashlc_create_proposed_transaction`. If there are no receivers (as selected
/// by `transparent_receiver`) for which at least `shielding_threshold` of value is
/// available to shield, fail with an error.
///
/// # Parameters
///
/// - db_data: A string represented as a sequence of UTF-8 bytes.
/// - db_data_len: The length of `db_data`, in bytes.
/// - account_uuid_bytes: a 16-byte array representing the UUID for an account
/// - memo: `null` to represent "no memo", or a pointer to an array containing exactly 512 bytes.
/// - shielding_threshold: the minimum value to be shielded for each receiver.
/// - transparent_receiver: `null` to represent "all receivers with shieldable funds", or a single
///   transparent address for which to shield funds. WARNING: Note that calling this with `null`
///   will leak the fact that all the addresses from which funds are drawn in the shielding
///   transaction belong to the same wallet *ON CHAIN*. This immutably reveals the shared ownership
///   of these addresses to all blockchain observers. If a caller wishes to avoid such linkability,
///   they should not pass `null` for this parameter; however, note that temporal correlations can
///   also heuristically be used to link addresses on-chain if funds from multiple addresses are
///   individually shielded in transactions that may be temporally clustered. Keeping transparent
///   activity private is very difficult; caveat emptor.
/// - network_id: The identifier for the network in use: 0 for testnet, 1 for mainnet.
/// - confirmations_policy: The minimum number of confirmations that are required for a UTXO to be considered
///   for shielding.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an alignment
///   of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - `shielding_threshold` a non-negative shielding threshold amount in zatoshi
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_propose_shielding(
    db_data: *const u8,
    db_data_len: usize,
    account_uuid_bytes: *const u8,
    memo: *const u8,
    shielding_threshold: u64,
    transparent_receiver: *const c_char,
    network_id: u32,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let memo_bytes = if memo.is_null() {
            MemoBytes::empty()
        } else {
            MemoBytes::from_bytes(unsafe { slice::from_raw_parts(memo, 512) })
                .map_err(|e| anyhow!("Invalid MemoBytes: {}", e))?
        };

        let shielding_threshold = Zatoshis::from_u64(shielding_threshold)
            .map_err(|_| anyhow!("Invalid amount, out of range"))?;

        let transparent_receiver = if transparent_receiver.is_null() {
            Ok(None)
        } else {
            match Address::decode(
                &network,
                unsafe { CStr::from_ptr(transparent_receiver) }.to_str()?,
            ) {
                None => Err(anyhow!("Transparent receiver is for the wrong network")),
                Some(addr) => match addr {
                    Address::Sapling(_) | Address::Unified(_) | Address::Tex(_) => {
                        Err(anyhow!("Transparent receiver is not a transparent address"))
                    }
                    Address::Transparent(addr) => {
                        // Zashi does not support standalone keys, so we do not request standalone receivers.
                        if db_data
                            .get_transparent_receivers(account_uuid, true, false)?
                            .contains_key(&TransparentReceiver::from(addr))
                        {
                            Ok(Some(addr))
                        } else {
                            Err(anyhow!("Transparent receiver does not belong to account"))
                        }
                    }
                },
            }
        }?;

        let confirmations_policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;

        // The target is the block after the chain tip, which includes unconfirmed funds. It needs
        // no anchor, so a call with nothing to shield returns no proposal while the scan trails the
        // tip. Upstream `propose_shielding` still refuses when there are funds to shield.
        let target_height = transparent_target_height(&db_data)?;
        let account_receivers = db_data
            .get_transparent_balances(account_uuid, target_height, confirmations_policy)
            .map_err(|e| {
                anyhow!(
                    "Error while fetching transparent balances for {:?}: {}",
                    account_uuid,
                    e,
                )
            })?;

        let shieldable = shieldable_values(
            &db_data,
            &account_receivers,
            target_height,
            confirmations_policy,
        )?;
        let from_addrs = legacy_receivers(&shielding_sources(
            account_receivers,
            &shieldable,
            transparent_receiver,
            shielding_threshold,
        ));

        if from_addrs.is_empty() {
            return Ok(ffi::BoxedSlice::none());
        };

        let account = db_data.get_account(account_uuid)?;
        let (change_strategy, input_selector) = zip317_helper(
            Some(memo_bytes),
            change_split_policy(account.as_ref().map(|a| a.source())),
        );
        let lock_inputs = None;
        let proposal = propose_shielding::<_, _, _, _, Infallible>(
            &mut db_data,
            &network,
            &input_selector,
            &change_strategy,
            shielding_threshold,
            &from_addrs,
            account_uuid,
            confirmations_policy,
            CoinbaseFilter::AllTransparentOutputs,
            MaxTransactionSize::ZIP_273_DEFAULT,
            lock_inputs,
        )
        .map_err(|e| anyhow!("Error while shielding transaction: {}", e))?;

        let encoded = Proposal::from_standard_proposal(&proposal).encode_to_vec();

        Ok(ffi::BoxedSlice::some(encoded))
    });
    unwrap_exc_or_null(res)
}

/// The receivers `propose_shielding` takes for `addresses`: legacy ones, because a shielding
/// transaction never spends a post-quantum coin.
fn legacy_receivers(addresses: &[TransparentAddress]) -> Vec<TransparentReceiver> {
    addresses
        .iter()
        .copied()
        .map(TransparentReceiver::Legacy)
        .collect()
}

/// Why [`shieldable_values`] failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
enum ShieldableValueError<E: std::fmt::Debug + std::fmt::Display> {
    /// The wallet could not list the outputs a shielding transaction may spend.
    #[error("Error while fetching the transparent outputs to shield: {0}")]
    Source(E),
    /// A receiver's outputs sum to more than `MAX_MONEY`.
    #[error("Balance overflowed MAX_MONEY.")]
    Overflow,
}

/// The value each legacy receiver of `account_receivers` holds that a shielding transaction may
/// spend at `target`: the outputs `propose_shielding` selects, read under `confirmations_policy`
/// for [`SpendPurpose::Shielding`], so the policy's zero-confirmation shielding allowance applies.
/// A receiver with no such output is absent.
///
/// The balances themselves count an output as spendable only once a payment may spend it, which
/// can take confirmations that shielding does not need.
fn shieldable_values<DbT>(
    db: &DbT,
    account_receivers: &TransparentBalances,
    target: wallet::TargetHeight,
    confirmations_policy: wallet::ConfirmationsPolicy,
) -> Result<HashMap<TransparentReceiver, Zatoshis>, ShieldableValueError<<DbT as InputSource>::Error>>
where
    DbT: InputSource,
    <DbT as InputSource>::Error: std::fmt::Debug + std::fmt::Display,
{
    let legacy: Vec<TransparentReceiver> = account_receivers
        .keys()
        .filter(|receiver| receiver.is_legacy())
        .copied()
        .collect();
    let outputs = db
        .get_spendable_transparent_outputs_for_addresses(
            &legacy,
            target,
            confirmations_policy,
            SpendPurpose::Shielding,
            CoinbaseFilter::AllTransparentOutputs,
            LockFilter::Policy(&LockedInputPolicy::Exclude),
        )
        .map_err(ShieldableValueError::Source)?;
    let mut values = HashMap::new();
    for output in outputs {
        let value = values.entry(output.recipient()).or_insert(Zatoshis::ZERO);
        *value = (*value + output.value()).ok_or(ShieldableValueError::Overflow)?;
    }
    Ok(values)
}

/// Selects the legacy transparent addresses a shielding transaction spends from.
///
/// An address qualifies when the value it may shield now, its entry in `shieldable` (see
/// [`shieldable_values`]), is at least `shielding_threshold`. If a specific address is requested,
/// or only one address qualifies, that address is selected. Otherwise, if any non-ephemeral
/// addresses qualify, all of them are selected, see the warnings associated with the documentation
/// of the `transparent_receiver` argument of `zcashlc_propose_shielding` for the privacy
/// considerations. Finally, if only ephemeral addresses qualify, exactly one of them is selected.
///
/// Post-quantum receivers are never shielded: a shielding input is a legacy transparent address.
fn shielding_sources(
    account_receivers: TransparentBalances,
    shieldable: &HashMap<TransparentReceiver, Zatoshis>,
    requested: Option<TransparentAddress>,
    shielding_threshold: Zatoshis,
) -> Vec<TransparentAddress> {
    let qualifies = |receiver: &TransparentReceiver| {
        shieldable
            .get(receiver)
            .is_some_and(|value| *value >= shielding_threshold)
    };
    match requested {
        Some(addr) => {
            let receiver = TransparentReceiver::from(addr);
            (account_receivers.contains_key(&receiver) && qualifies(&receiver))
                .then_some(addr)
                .into_iter()
                .collect()
        }
        None => {
            let (ephemeral, non_ephemeral): (Vec<_>, Vec<_>) = account_receivers
                .into_iter()
                .filter(|(receiver, _)| qualifies(receiver))
                .filter_map(|(receiver, value)| {
                    receiver.legacy().copied().map(|addr| (addr, value))
                })
                .partition(|(_, (origin, _))| {
                    matches!(
                        origin,
                        TransparentKeyOrigin::Derived { scope } if *scope
                            == TransparentKeyScope::EPHEMERAL
                    )
                });

            if non_ephemeral.is_empty() {
                ephemeral
                    .into_iter()
                    .take(1)
                    .map(|(addr, _)| addr)
                    .collect()
            } else {
                non_ephemeral.into_iter().map(|(addr, _)| addr).collect()
            }
        }
    }
}

/// The expiry height the transaction-building FFIs ask librustzcash for, as a rule over plain
/// inputs so it tests without a wallet; `requested_expiry_height` derives the inputs from a
/// proposal. `None` leaves it to the builder, as every proposal got before NU7: 40 blocks past the
/// target (20 below Blossom), or the ZIP 318 rolling expiry for a canonical crossing, which refuses
/// an explicit expiry. Once NU7 is active at the target height, 40 blocks are under 17 minutes, so
/// the transaction gets the 120-block default, which is also the builder's own default from NU7.
fn explicit_expiry_height<P: Parameters>(
    params: &P,
    target_height: BlockHeight,
    any_canonical_crossing: bool,
) -> Option<BlockHeight> {
    if any_canonical_crossing || !params.is_nu_active(NetworkUpgrade::Nu7, target_height) {
        None
    } else {
        Some(target_height + block_spacing::default_tx_expiry_delta(params, target_height))
    }
}

/// Whether any step of `proposal` will be built as a ZIP 318 canonical crossing, asked as
/// librustzcash's builder asks it: of the wallet's pool-migration parameters, at the canonical fee
/// for the proposal's target height.
///
/// This mirrors, applied to every step, librustzcash's non-public
/// `zcash_client_backend::data_api::wallet::step_is_canonical_crossing`, so nothing but this note
/// ties the two together. Re-check it against that function on every librustzcash bump. If they
/// disagree, a send either fails with `ExpiryHeightConflictsWithCanonicalCrossing` (an explicit
/// expiry given to a crossing) or takes the builder's own default expiry (an explicit expiry
/// withheld from a transaction that is not a crossing).
///
/// The check, and the explicit expiry it guards (see `explicit_expiry_height`), date from a builder
/// whose default expiry was a fixed 40 blocks. The builder's default is NU7-aware now
/// (`zcash_primitives::transaction::builder::default_tx_expiry_delta`), so the explicit expiry
/// repeats it and both can go.
fn proposal_has_canonical_crossing<P, DbT, FeeRuleT, NoteRef>(
    params: &P,
    wallet_db: &DbT,
    proposal: &zcash_client_backend::proposal::Proposal<FeeRuleT, NoteRef>,
) -> bool
where
    P: Parameters,
    DbT: WalletRead,
{
    let pool_migration_params = wallet_db.pool_migration_params(params);
    canonical_crossing_fee(params, BlockHeight::from(proposal.min_target_height())).is_ok_and(
        |fee| {
            proposal
                .steps()
                .iter()
                .any(|step| step.is_canonical_crossing(&pool_migration_params, fee))
        },
    )
}

/// The expiry height the transaction-building FFIs, `zcashlc_create_proposed_transactions` and
/// `zcashlc_create_pczt_from_proposal`, ask librustzcash for when they build `proposal`:
/// [`explicit_expiry_height`] at the proposal's target height, told whether any step is a
/// canonical crossing. Both go through here so the two builds cannot decide differently.
fn requested_expiry_height<P, DbT, FeeRuleT, NoteRef>(
    params: &P,
    wallet_db: &DbT,
    proposal: &zcash_client_backend::proposal::Proposal<FeeRuleT, NoteRef>,
) -> Option<BlockHeight>
where
    P: Parameters,
    DbT: WalletRead,
{
    explicit_expiry_height(
        params,
        BlockHeight::from(proposal.min_target_height()),
        proposal_has_canonical_crossing(params, wallet_db, proposal),
    )
}

/// Creates a transaction from the given proposal.
///
/// Returns the row index of the newly-created transaction in the `transactions` table
/// within the data database. The caller can read the raw transaction bytes from the `raw`
/// column in order to broadcast the transaction to the network.
///
/// Do not call this multiple times in parallel, or you will generate transactions that
/// double-spend the same notes.
///
/// # Parameters
/// - `seed`: the seed the spending key's account was derived from, which signs the proposal's
///   post-quantum transparent inputs, or null when it has none. A proposal from
///   [`zcashlc_propose_transfer`] or [`zcashlc_propose_transfer_from_uri`] spends post-quantum coins
///   once the account's shielded funds run out. The seed is checked against the account before
///   anything is derived from it. It is used for this call only: it is never stored, and it never
///   enters an error message or a log line.
/// - `spend_params`: A pointer to a buffer containing the operating system path of the Sapling
///   spend proving parameters, in the operating system's preferred path representation.
/// - `spend_params_len`: the length of the `spend_params` buffer.
/// - `output_params`: A pointer to a buffer containing the operating system path of the Sapling
///   output proving parameters, in the operating system's preferred path representation.
/// - `output_params_len`: the length of the `output_params` buffer.
/// - `ovk_policy`: how the outgoing viewing key is used to encrypt the transactions' outputs:
///   `0` (Sender) lets the sending account's OVK recover them, `1` (Discard) makes them
///   unrecoverable by any OVK, so nobody holding the sender's keys can learn the recipients
///   or amounts from the chain. Any other value is an error.
///
/// The Sapling parameters are only loaded when the proposal has a Sapling input, payment, change
/// or dummy output (see `zcashlc_proposal_requires_sapling_params`). For any other proposal,
/// `spend_params` and `output_params` may be null and the files they name need not exist.
///
/// Besides the kinds a transaction-building failure is classified as, the error report's kind is:
/// - [`ErrorKind::QuantumSafeSeedRequired`] when the proposal spends a post-quantum coin and `seed`
///   is null; nothing is stored;
/// - [`ErrorKind::QuantumSafeSeedMismatch`] when `seed` is not the account's seed, in which case
///   nothing was derived;
/// - [`ErrorKind::QuantumSafeAccountNotSeedDerived`] when a seed is given for an account that is not
///   derived from a seed;
/// - [`ErrorKind::QuantumSafeDerivationRefused`] when librustzcash refuses the derivation, which
///   it does only for a seed outside the ZIP 32 length range, and that seed is refused as a
///   mismatch first, so this kind is not expected here in practice;
/// - [`ErrorKind::AccountNotFound`] when a seed is given and no account of the wallet matches the
///   spending key.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the
///   function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `proposal_ptr` must be non-null and valid for reads for `proposal_len` bytes, and it
///   must have an alignment of `1`. Its contents must be an encoded Proposal protobuf.
/// - The memory referenced by `proposal_ptr` must not be mutated for the duration of the
///   function call.
/// - The total size `proposal_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `usk_ptr` must be non-null and must point to an array of `usk_len` bytes containing
///   a unified spending key encoded as returned from the `zcashlc_create_account` or
///   `zcashlc_derive_spending_key` functions.
/// - The memory referenced by `usk_ptr` must not be mutated for the duration of the
///   function call.
/// - The total size `usk_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `spend_params` must be null or valid for reads for `spend_params_len` bytes,
///   and it must have an alignment of `1`.
/// - The memory referenced by `spend_params` must not be mutated for the duration of the
///   function call.
/// - The total size `spend_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `output_params` must be null or valid for reads for `output_params_len` bytes,
///   and it must have an alignment of `1`.
/// - The memory referenced by `output_params` must not be mutated for the duration of the
///   function call.
/// - The total size `output_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `seed` must be null, or non-null and valid for reads for `seed_len` bytes, with an alignment
///   of `1`.
/// - The memory referenced by `seed` must not be mutated for the duration of the function call.
/// - The total size `seed_len` must be no larger than `isize::MAX`. See the safety documentation
///   of pointer::offset.
///
/// `size_bound` is checked before anything is built, as for [`zcashlc_propose_transfer`]; all
/// `-1` checks consensus only, which the builder does regardless.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn zcashlc_create_proposed_transactions(
    db_data: *const u8,
    db_data_len: usize,
    proposal_ptr: *const u8,
    proposal_len: usize,
    usk_ptr: *const u8,
    usk_len: usize,
    spend_params: *const u8,
    spend_params_len: usize,
    output_params: *const u8,
    output_params_len: usize,
    network_id: u32,
    ovk_policy: u32,
    size_bound: ffi::FfiTransactionSizeBound,
    seed: *const u8,
    seed_len: usize,
) -> *mut ffi::TxIds {
    const CONTEXT: &str = "create_proposed_transactions";

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let size_bound = size_bound::TransactionSizeBound::try_from(size_bound)?;
        // The seed is copied into a value that erases it when dropped, at the end of this call.
        let seed = (!seed.is_null())
            .then(|| Secret::new((unsafe { slice::from_raw_parts(seed, seed_len) }).to_vec()));
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let ovk_policy = parse_ovk_policy(ovk_policy)?;
        let proposal_proto =
            Proposal::decode(unsafe { slice::from_raw_parts(proposal_ptr, proposal_len) })
                .map_err(|e| {
                    debug!("{CONTEXT}: proposal did not decode: {e}");
                    ClassifiedError::new(
                        CONTEXT,
                        ErrorKind::ProposalInvalid,
                        "the proposal could not be decoded",
                    )
                })?;
        // Loads the Sapling parameters only when the proposal has a Sapling bundle to prove, so a
        // proposal that never touches Sapling builds even when the parameter files are absent.
        let prover = unsafe {
            sapling_prover::SaplingProver::for_proposal(
                &proposal_proto,
                spend_params,
                spend_params_len,
                output_params,
                output_params_len,
            )
        }?;
        let proposal = proposal_proto.try_into_standard_proposal(&network, &db_data)?;
        size_bound::enforce(&proposal, &network, &size_bound, CONTEXT)?;
        let usk = unsafe { decode_usk(usk_ptr, usk_len) }?;
        let spending_keys = quantum_safe::spending_keys(&db_data, usk, seed)
            .map_err(|e| e.into_ffi_error(CONTEXT))?;
        let expiry_height = requested_expiry_height(&network, &db_data, &proposal);

        let txids = create_proposed_transactions::<_, _, Infallible, _, Infallible, _>(
            &mut db_data,
            &network,
            &SystemClock,
            &mut system_rng(),
            &prover,
            &prover,
            &spending_keys,
            ovk_policy,
            &proposal,
            expiry_height,
        )
        .map_err(|e| {
            debug!("{CONTEXT} failed: {e}");
            ClassifiedError::classify(CONTEXT, &e)
        })?;

        Ok(ffi::TxIds::ptr_from_vec(
            txids.into_iter().map(|txid| *txid.as_ref()).collect(),
        ))
    });
    unwrap_exc_or_null(res)
}

/// Returns transaction data directly from the wallet store.
///
/// This works for any stored transaction, including received transactions. It deliberately does
/// not depend on wallet history views, which may omit a stored transaction until all of the view's
/// derived relations are populated. If the transaction is unknown or its raw bytes are not
/// available, the returned [`ffi::TransactionData`] has a null `raw` pointer.
///
/// Parsing an unmined transaction requires a known consensus branch. Consequently, an
/// expiry-disabled unmined transaction whose branch cannot be inferred is reported through the
/// last-error channel instead of being returned as unavailable.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and must contain a
///   valid operating-system path.
/// - `txid_bytes` must be non-null and valid for reads for exactly 32 bytes.
/// - Call [`ffi::zcashlc_free_transaction_data`] to free the returned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_transaction(
    db_data: *const u8,
    db_data_len: usize,
    txid_bytes: *const u8,
    network_id: u32,
) -> *mut ffi::TransactionData {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let txid_bytes = unsafe { *(txid_bytes.cast::<[u8; 32]>()) };
        let txid = TxId::from_bytes(txid_bytes);
        let Some(transaction) = db_data
            .get_transaction(txid)
            .map_err(|e| anyhow!("Failed to read transaction {txid}: {e:?}"))?
        else {
            return Ok(ffi::TransactionData::unavailable(txid_bytes));
        };

        let expiry_height = u32::from(transaction.expiry_height());
        let mut raw = Vec::new();
        transaction
            .write(&mut raw)
            .map_err(|e| anyhow!("Failed to encode transaction {txid}: {e}"))?;

        Ok(ffi::TransactionData::from_parts(
            *transaction.txid().as_ref(),
            raw,
            expiry_height,
        ))
    });

    unwrap_exc_or_null(res)
}

/// Creates a partially-constructed (unsigned without proofs) transaction from the given proposal.
///
/// Returns the partially constructed transaction in the `postcard` format generated by the `pczt`
/// crate.
///
/// Do not call this multiple times in parallel, or you will generate pczt instances that, if
/// finalized, would double-spend the same notes.
///
/// # Parameters
/// - `db_data`: A pointer to a buffer containing the operating system path of the wallet database,
///   in the operating system's preferred path representation.
/// - `db_data_len`: The length of the `db_data` buffer.
/// - `proposal_ptr`: A pointer to a buffer containing an encoded `Proposal` protobuf.
/// - `proposal_len`: The length of the `proposal_ptr` buffer.
/// - `account_uuid_bytes`: A pointer to the 16-byte representaion of the account UUID.
/// - `size_bound`: checked before the PCZT is created, as for [`zcashlc_propose_transfer`]; all
///   `-1` checks consensus only. A proposal exceeding it fails as `TransactionTooLarge`.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `proposal_ptr` must be non-null and valid for reads for `proposal_len` bytes, and it
///   must have an alignment of `1`.
/// - The memory referenced by `proposal_ptr` must not be mutated for the duration of the
///   function call.
/// - The total size `proposal_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `account_uuid_bytes` must not be mutated for the duration of the
///   function call.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_create_pczt_from_proposal(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    proposal_ptr: *const u8,
    proposal_len: usize,
    account_uuid_bytes: *const u8,
    size_bound: ffi::FfiTransactionSizeBound,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let size_bound = size_bound::TransactionSizeBound::try_from(size_bound)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let proposal =
            Proposal::decode(unsafe { slice::from_raw_parts(proposal_ptr, proposal_len) })
                .map_err(|e| anyhow!("Invalid proposal: {}", e))?
                .try_into_standard_proposal(&network, &db_data)?;
        size_bound::enforce(
            &proposal,
            &network,
            &size_bound,
            "create_pczt_from_proposal",
        )?;

        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        if proposal.steps().len() == 1 {
            let target_expiry_height = requested_expiry_height(&network, &db_data, &proposal);
            let orchard_pool_padding = BundlePadding::DEFAULT;
            let pczt = create_pczt_from_proposal::<_, _, Infallible, _, Infallible, _>(
                &mut db_data,
                &network,
                &SystemClock,
                &mut system_rng(),
                account_uuid,
                OvkPolicy::Sender,
                &proposal,
                target_expiry_height,
                orchard_pool_padding,
            )
            .and_then(pczt_errors::refuse_post_quantum_outputs)
            .map_err(|e| pczt_errors::pczt_creation_error(e).into_ffi_error())?;

            Ok(ffi::BoxedSlice::some(pczt.serialize().map_err(|e| {
                anyhow!("Failed to serialize PCZT: {:?}", e)
            })?))
        } else {
            Err(anyhow!(
                "Multi-step proposals are not yet supported for PCZT generation."
            ))
        }
    });
    unwrap_exc_or_null(res)
}

/// Redacts information from the given PCZT that is unnecessary for the Signer role.
///
/// Returns the updated PCZT in its serialized format.
///
/// # Parameters
/// - `pczt_ptr`: A pointer to a byte array containing the encoded partially-constructed
///   transaction to be redacted.
/// - `pczt_len`: The length of the `pczt_ptr` buffer.
///
/// # Safety
///
/// - `pczt_ptr` must be non-null and valid for reads for `pczt_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `pczt_ptr` must not be mutated for the duration of the function
///   call.
/// - The total size `pczt_len` must be no larger than `isize::MAX`. See the safety documentation
///   of `pointer::offset`.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_redact_pczt_for_signer(
    pczt_ptr: *const u8,
    pczt_len: usize,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let pczt_bytes = unsafe { slice::from_raw_parts(pczt_ptr, pczt_len) };
        let pczt = Pczt::parse(pczt_bytes).map_err(|e| anyhow!("Invalid PCZT: {:?}", e))?;

        // Keystone's ordinary send flow signs the full (non-compacted) signer
        // view: deployed firmware predates the compact view and, for v5
        // transactions, the v2 PCZT encoding (which `Pczt::serialize` only
        // selects when the content requires it). Do not switch this to
        // `SignerView::Compact` without confirming the target signer supports
        // it — the compact view here caused missing-signature failures at
        // extraction (#1863 regression).
        let redacted_pczt = redact_pczt_for_signer(&pczt, SignerView::Full);

        Ok(ffi::BoxedSlice::some(redacted_pczt.serialize().map_err(
            |e| anyhow!("Failed to serialize redacted PCZT: {:?}", e),
        )?))
    });
    unwrap_exc_or_null(res)
}

/// Returns `true` if this PCZT requires Sapling proofs (and thus the caller needs to have
/// downloaded them). If the PCZT is invalid, `false` will be returned.
///
/// # Parameters
/// - `pczt_ptr`: A pointer to a byte array containing the encoded partially-constructed
///   transaction to be redacted.
/// - `pczt_len`: The length of the `pczt_ptr` buffer.
///
/// # Safety
///
/// - `pczt_ptr` must be non-null and valid for reads for `pczt_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `pczt_ptr` must not be mutated for the duration of the function
///   call.
/// - The total size `pczt_len` must be no larger than `isize::MAX`. See the safety documentation
///   of `pointer::offset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_pczt_requires_sapling_proofs(
    pczt_ptr: *const u8,
    pczt_len: usize,
) -> bool {
    let res = catch_panic(|| {
        let pczt_bytes = unsafe { slice::from_raw_parts(pczt_ptr, pczt_len) };
        let pczt = Pczt::parse(pczt_bytes).map_err(|e| anyhow!("Invalid PCZT: {:?}", e))?;

        let prover = Prover::new(pczt).map_err(pczt_errors::InvalidPcztError::from)?;

        Ok(prover.requires_sapling_proofs())
    });

    // The only error we can encounter here is an invalid PCZT. Pretend we don't need
    // Sapling proofs so the caller doesn't block on Sapling parameter fetching, and
    // instead calls `zcashlc_add_proofs_to_pczt` which will report the same error
    // correctly.
    unwrap_exc_or(res, false)
}

/// Adds proofs to the given PCZT.
///
/// Returns the updated PCZT in its serialized format.
///
/// # Parameters
/// - `pczt_ptr`: A pointer to a byte array containing the encoded partially-constructed
///   transaction for which proofs will be computed.
/// - `pczt_len`: The length of the `pczt_ptr` buffer.
/// - `spend_params`: A pointer to a buffer containing the operating system path of the Sapling
///   spend proving parameters, in the operating system's preferred path representation.
/// - `spend_params_len`: the length of the `spend_params` buffer.
/// - `output_params`: A pointer to a buffer containing the operating system path of the Sapling
///   output proving parameters, in the operating system's preferred path representation.
/// - `output_params_len`: the length of the `output_params` buffer.
///
/// # Safety
///
/// - `pczt_ptr` must be non-null and valid for reads for `pczt_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `pczt_ptr` must not be mutated for the duration of the function
///   call.
/// - The total size `pczt_len` must be no larger than `isize::MAX`. See the safety documentation
///   of `pointer::offset`.
/// - `spend_params` must be non-null and valid for reads for `spend_params_len` bytes, and it must
///   have an alignment of `1`.
/// - The memory referenced by `spend_params` must not be mutated for the duration of the function
///   call.
/// - The total size `spend_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `output_params` must be non-null and valid for reads for `output_params_len` bytes, and it
///   must have an alignment of `1`.
/// - The memory referenced by `output_params` must not be mutated for the duration of the function
///   call.
/// - The total size `output_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_add_proofs_to_pczt(
    pczt_ptr: *const u8,
    pczt_len: usize,
    spend_params: *const u8,
    spend_params_len: usize,
    output_params: *const u8,
    output_params_len: usize,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let pczt_bytes = unsafe { slice::from_raw_parts(pczt_ptr, pczt_len) };
        let pczt = Pczt::parse(pczt_bytes).map_err(|e| anyhow!("Invalid PCZT: {:?}", e))?;

        // The Orchard proving key must be built for the circuit governing the Orchard pool
        // under the consensus branch this PCZT was created for; derive it from the PCZT's
        // consensus branch id before the PCZT is consumed by the prover.
        let pczt_branch_id = BranchId::try_from(*pczt.global().consensus_branch_id())
            .map_err(|_| anyhow!("PCZT has an invalid consensus branch id"))?;

        let mut prover = Prover::new(pczt).map_err(pczt_errors::InvalidPcztError::from)?;

        // Orchard and Ironwood share the Orchard-family proving system. The circuit
        // governing each pool under this PCZT's consensus branch selects the proving
        // key; derive it from the branch id per pool. `cached_orchard_proving_key`
        // returns a shared key per circuit version, so the Orchard and Ironwood
        // proofs reuse one key once NU6.3 collapses both onto the PostNu6_3 circuit.
        let circuit_version_for = |pool| {
            zcash_primitives::transaction::components::orchard::bundle_version_for_branch(
                pczt_branch_id,
                pool,
            )
            .map(|v| v.circuit_version())
        };

        if prover.requires_orchard_proof() {
            let circuit_version =
                circuit_version_for(orchard::ValuePool::Orchard).ok_or_else(|| {
                    anyhow!("PCZT's consensus branch does not support the Orchard pool")
                })?;
            prover = prover
                .create_orchard_proof(
                    system_rng(),
                    zcash_primitives::transaction::builder::cached_orchard_proving_key(
                        circuit_version,
                    ),
                )
                .map_err(|e| anyhow!("Failed to create Orchard proof for PCZT: {:?}", e))?;
        }
        assert!(!prover.requires_orchard_proof());

        if prover.requires_ironwood_proof() {
            // Post-NU6.3 proposals route orchard-receiver outputs and change
            // into Ironwood bundles (the Orchard turnstile forbids adding value
            // to Orchard once NU6.3 is active), so any PCZT built after
            // activation can carry an Ironwood bundle that must be proven before
            // extraction — otherwise a hardware-signed transaction fails at
            // extract with MissingProof. The Ironwood bundle uses the PostNu6_3
            // circuit (the fixed circuit plus the `disableCrossAddress`
            // constraint), a distinct proving key from the Orchard pool's.
            let circuit_version =
                circuit_version_for(orchard::ValuePool::Ironwood).ok_or_else(|| {
                    anyhow!("PCZT's consensus branch does not support the Ironwood pool")
                })?;
            prover = prover
                .create_ironwood_proof(
                    system_rng(),
                    zcash_primitives::transaction::builder::cached_orchard_proving_key(
                        circuit_version,
                    ),
                )
                .map_err(|e| anyhow!("Failed to create Ironwood proof for PCZT: {:?}", e))?;
        }
        assert!(!prover.requires_ironwood_proof());

        if prover.requires_sapling_proofs() {
            if spend_params.is_null() {
                return Err(anyhow!("Sapling Spend parameters are required"));
            }
            if output_params.is_null() {
                return Err(anyhow!("Sapling Output parameters are required"));
            }

            let spend_params = Path::new(OsStr::from_bytes(unsafe {
                slice::from_raw_parts(spend_params, spend_params_len)
            }));
            let output_params = Path::new(OsStr::from_bytes(unsafe {
                slice::from_raw_parts(output_params, output_params_len)
            }));
            let local_prover = LocalTxProver::new(spend_params, output_params);

            prover = prover
                .create_sapling_proofs(system_rng(), &local_prover, &local_prover)
                .map_err(|e| anyhow!("Failed to create Sapling proofs for PCZT: {:?}", e))?;
        }
        assert!(!prover.requires_sapling_proofs());

        let pczt_with_proofs = prover.finish();

        Ok(ffi::BoxedSlice::some(
            pczt_with_proofs
                .serialize()
                .map_err(|e| anyhow!("Failed to serialize proven PCZT: {:?}", e))?,
        ))
    });
    unwrap_exc_or_null(res)
}

/// Takes a PCZT that has been separately proven and signed, finalizes it, and stores it
/// in the wallet.
///
/// Returns the txid of the completed transaction as a byte array.
///
/// # Parameters
/// - `db_data`: A pointer to a buffer containing the operating system path of the wallet database,
///   in the operating system's preferred path representation.
/// - `db_data_len`: The length of the `db_data` buffer.
/// - `pczt_with_proofs`: A pointer to a byte array containing the encoded partially-constructed
///   transaction to which proofs have been added.
/// - `pczt_with_proofs_len`: The length of the `pczt_with_proofs` buffer.
/// - `pczt_with_sigs_ptr`: A pointer to a byte array containing the encoded partially-constructed
///   transaction to which signatures have been added.
/// - `pczt_with_sigs_len`: The length of the `pczt_with_sigs` buffer.
/// - `spend_params`: A pointer to a buffer containing the operating system path of the Sapling
///   spend proving parameters, in the operating system's preferred path representation.
/// - `spend_params_len`: the length of the `spend_params` buffer.
/// - `output_params`: A pointer to a buffer containing the operating system path of the Sapling
///   output proving parameters, in the operating system's preferred path representation.
/// - `output_params_len`: the length of the `output_params` buffer.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `pczt_with_proofs_ptr` must be non-null and valid for reads for `pczt_with_proofs_len` bytes,
///   and it must have an alignment of `1`.
/// - The memory referenced by `pczt_with_proofs_ptr` must not be mutated for the duration of the
///   function call.
/// - The total size `pczt_with_proofs_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `pczt_with_sigs_ptr` must be non-null and valid for reads for `pczt_with_sigs_len` bytes, and
///   it must have an alignment of `1`.
/// - The memory referenced by `pczt_with_sigs_ptr` must not be mutated for the duration of the
///   function call.
/// - The total size `pczt_with_sigs_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `spend_params` must either be null, or it must be valid for reads for `spend_params_len` bytes
///   and have an alignment of `1`.
/// - The memory referenced by `spend_params` must not be mutated for the duration of the function
///   call.
/// - The total size `spend_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of `pointer::offset`.
/// - `output_params` must either be null, or it must be valid for reads for `output_params_len`
///   bytes and have an alignment of `1`.
/// - The memory referenced by `output_params` must not be mutated for the duration of the function
///   call.
/// - The total size `output_params_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned pointer
///   when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_extract_and_store_from_pczt(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    pczt_with_proofs_ptr: *const u8,
    pczt_with_proofs_len: usize,
    pczt_with_sigs_ptr: *const u8,
    pczt_with_sigs_len: usize,
    spend_params: *const u8,
    spend_params_len: usize,
    output_params: *const u8,
    output_params_len: usize,
) -> *mut ffi::BoxedSlice {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let pczt_with_proofs_bytes =
            unsafe { slice::from_raw_parts(pczt_with_proofs_ptr, pczt_with_proofs_len) };
        let pczt_with_proofs =
            Pczt::parse(pczt_with_proofs_bytes).map_err(|e| anyhow!("Invalid PCZT: {:?}", e))?;

        let pczt_with_sigs_bytes =
            unsafe { slice::from_raw_parts(pczt_with_sigs_ptr, pczt_with_sigs_len) };
        let pczt_with_sigs =
            Pczt::parse(pczt_with_sigs_bytes).map_err(|e| anyhow!("Invalid PCZT: {:?}", e))?;

        let sapling_vk = (!spend_params.is_null() && !output_params.is_null()).then(|| {
            let spend_params = Path::new(OsStr::from_bytes(unsafe {
                slice::from_raw_parts(spend_params, spend_params_len)
            }));
            let output_params = Path::new(OsStr::from_bytes(unsafe {
                slice::from_raw_parts(output_params, output_params_len)
            }));

            let prover = LocalTxProver::new(spend_params, output_params);
            prover.verifying_keys()
        });

        let pczt = Combiner::new(vec![pczt_with_proofs, pczt_with_sigs])
            .combine()
            .map_err(|e| anyhow!("Failed to combine PCZTs: {:?}", e))?;

        let txid = extract_and_store_transaction_from_pczt::<_, ()>(
            &mut db_data,
            &SystemClock,
            &mut system_rng(),
            pczt,
            sapling_vk.as_ref().map(|(s, o)| (s, o)),
            None,
        )
        .map_err(|e| anyhow!("Failed to extract transaction from PCZT: {:?}", e))?;

        Ok(ffi::BoxedSlice::some(txid.as_ref().to_vec()))
    });
    unwrap_exc_or_null(res)
}

/// Sets the transaction status to the provided value.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the
///   function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `txid_bytes` must be non-null and valid for reads for `db_data_len` bytes, and it must have
///   an alignment of `1`.
/// - The memory referenced by `txid_bytes_len` must not be mutated for the duration of the
///   function call.
/// - The total size `txid_bytes_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_set_transaction_status(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    txid_bytes: *const u8,
    txid_bytes_len: usize,
    status: ffi::TransactionStatus,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let txid_bytes = unsafe { slice::from_raw_parts(txid_bytes, txid_bytes_len) };
        let txid = TxId::read(txid_bytes)?;

        let status = match status {
            ffi::TransactionStatus::TxidNotRecognized => TransactionStatus::TxidNotRecognized,
            ffi::TransactionStatus::NotInMainChain => TransactionStatus::NotInMainChain,
            ffi::TransactionStatus::Mined(h) => TransactionStatus::Mined(BlockHeight::from(h)),
        };

        db_data
            .set_transaction_status(txid, status)
            .map_err(|e| anyhow!("Error setting transaction status for txid {}: {}", txid, e))?;

        Ok(true)
    });

    unwrap_exc_or(res, false)
}

/// Marks the given transaction as trusted or untrusted, in the sense of [ZIP 315]: the outputs of
/// a trusted transaction become spendable after the policy's `trusted` confirmations even though
/// they were not produced by this wallet.
///
/// The transaction must already be stored in `db_data` (for instance through
/// [`zcashlc_decrypt_and_store_transaction`], which stores nothing for a transaction that does not
/// involve the wallet). Returns `true` on success and `false` with the last error set otherwise,
/// including when the transaction is not stored, so `true` always means the status was recorded.
///
/// [ZIP 315]: https://zips.z.cash/zip-0315
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the
///   function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `txid_bytes` must be non-null and valid for reads for `txid_bytes_len` bytes, and it must
///   have an alignment of `1`.
/// - The memory referenced by `txid_bytes` must not be mutated for the duration of the
///   function call.
/// - The total size `txid_bytes_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_set_transaction_trust(
    db_data: *const u8,
    db_data_len: usize,
    txid_bytes: *const u8,
    txid_bytes_len: usize,
    trusted: bool,
    network_id: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let txid_bytes = unsafe { slice::from_raw_parts(txid_bytes, txid_bytes_len) };
        let txid = TxId::read(txid_bytes)?;

        set_trust_of_stored_transaction(&mut db_data, txid, trusted)?;

        Ok(true)
    });

    unwrap_exc_or(res, false)
}

/// Sets the trust status of a transaction this wallet has stored, failing when it has not.
///
/// `WalletWrite::set_tx_trust` is an update that succeeds without touching a row when the
/// transaction is unknown, and `decrypt_and_store_transaction` stores nothing for a transaction
/// that does not involve the wallet. Checking first is what lets a caller tell "trusted" apart from
/// "there was nothing to trust".
fn set_trust_of_stored_transaction<W>(
    db_data: &mut W,
    txid: TxId,
    trusted: bool,
) -> anyhow::Result<()>
where
    W: WalletRead + WalletWrite,
    <W as WalletRead>::Error: std::fmt::Display,
{
    let stored = db_data
        .get_transaction(txid)
        .map_err(|e| anyhow!("Error looking up txid {}: {}", txid, e))?
        .is_some();
    if !stored {
        return Err(anyhow!(
            "Transaction {} is not stored in this wallet; its trust status was not set",
            txid
        ));
    }

    db_data
        .set_tx_trust(txid, trusted)
        .map_err(|e| anyhow!("Error setting the trust status of txid {}: {}", txid, e))
}

/// Returns a list of transaction data requests that the network client should satisfy.
///
/// A `TransactionsInvolvingAddress` request names the lookup address of its receiver and the kind
/// of receiver it is: see [`ffi::TransparentReceiverKind`].
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_transaction_data_requests`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_transaction_data_requests(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) -> *mut ffi::TransactionDataRequests {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        Ok(ffi::TransactionDataRequests::ptr_from_vec(
            db_data
                .transaction_data_requests()?
                .into_iter()
                .map(|req| match req {
                    TransactionDataRequest::GetStatus(txid) => {
                        Ok(ffi::TransactionDataRequest::GetStatus(txid.into()))
                    }
                    TransactionDataRequest::Enhancement(txid) => {
                        Ok(ffi::TransactionDataRequest::Enhancement(txid.into()))
                    }
                    TransactionDataRequest::TransactionsInvolvingAddress(v) => {
                        // A server is asked about every receiver by its lookup address, which for
                        // a post-quantum receiver is a Unified Address holding only that receiver.
                        let address = CString::new(v.lookup_address(&network).encode())?;
                        Ok(ffi::TransactionDataRequest::TransactionsInvolvingAddress {
                            address: address.into_raw(),
                            receiver_kind: ffi::TransparentReceiverKind::of(&v.address()),
                            block_range_start: v.block_range_start().into(),
                            block_range_end: v
                                .block_range_end()
                                .map_or(-1, |h| u32::from(h).into()),
                            request_at: v.request_at().map_or(-1, |t| {
                                t.duration_since(UNIX_EPOCH)
                                    .expect("SystemTime should never be before the epoch")
                                    .as_secs()
                                    .try_into()
                                    .expect("we have time before a SystemTime overflows i64")
                            }),
                            tx_status_filter: ffi::TransactionStatusFilter::from_rust(
                                v.tx_status_filter().clone(),
                            ),
                            output_status_filter: ffi::OutputStatusFilter::from_rust(
                                v.output_status_filter().clone(),
                            ),
                        })
                    }
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
        ))
    });
    unwrap_exc_or_null(res)
}

/// Records that the caller checked the transactions involving the receiver of a
/// `TransactionsInvolvingAddress` request through `as_of_height`, the last height of the request's
/// range.
///
/// The request is rebuilt from the fields `zcashlc_transaction_data_requests` returned for it:
/// `address`, `block_range_start`, `block_range_end` and `request_at` (both `-1` when absent),
/// `tx_status_filter` and `output_status_filter`. `address` must be the request's lookup address
/// exactly as returned.
///
/// For a post-quantum receiver, call it only after the server's whole reply to the request is
/// stored with [`zcashlc_store_pq_history`], even when the reply was empty, with `as_of_height`
/// the request's `block_range_end - 1`. The request may be passed back with a smaller
/// `block_range_end`, covering the first part of the listed range: its receiver, start, request
/// time and filters stay the same, `as_of_height` is then its end - 1, and the wallet's next
/// request for the receiver starts after it. Never call it after a request the server cannot
/// serve, a partial or failed reply, or a failed store.
///
/// Returns `true` on success. Returns `false`, with the last error set, when the fields are not
/// those of a request (an address that is not a lookup address, an end or a request time out of
/// range), or when the wallet refuses the notification, as it does for an `as_of_height` other
/// than the last height of a request that has an end (for a request without one, `block_range_end`
/// of `-1`, its `as_of_height` is not compared with an end), or fails to record it.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `address` must be non-null and must point to a null-terminated UTF-8 string.
/// - The memory referenced by `address` must not be mutated for the duration of the function call.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // the wallet, then the fields of the request it names
pub unsafe extern "C" fn zcashlc_notify_address_checked(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    address: *const c_char,
    block_range_start: u32,
    block_range_end: i64,
    request_at: i64,
    tx_status_filter: ffi::TransactionStatusFilter,
    output_status_filter: ffi::OutputStatusFilter,
    as_of_height: u32,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let address = unsafe { CStr::from_ptr(address) }.to_str()?;
        let fields = pq_history::RequestFields::from_ffi(
            block_range_start,
            block_range_end,
            request_at,
            tx_status_filter.into_rust(),
            output_status_filter.into_rust(),
        )?;
        let as_of_height = BlockHeight::from_u32(as_of_height);
        let request = pq_history::address_request(&network, address, fields)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        db_data.notify_address_checked(request, as_of_height)?;
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Stores the server's reply to a post-quantum history request, each transaction the way
/// [`zcashlc_decrypt_and_store_transaction`] stores one, in the order librustzcash requires for
/// post-quantum history: increasing mined height, transactions with no mined height last, and
/// within one block each transaction after the transactions of the reply whose outputs it spends.
/// The server chooses the order of its reply, and ordering it takes O(n log n) time for its `n`
/// transactions and their inputs, whatever that order.
///
/// The reply is passed as one buffer, `tx_bytes`, holding the encodings of its transactions one
/// after the other, and `txs`, one entry per transaction in the same order, giving the length of
/// its encoding and its mined height. Every transaction is parsed before any is stored, so a reply
/// with a transaction that cannot be parsed stores nothing. An empty reply stores nothing and
/// succeeds.
///
/// Nothing is recorded as checked: on success, call [`zcashlc_notify_address_checked`] for the
/// request. The caller bounds the reply before calling this.
///
/// Returns `true` on success. Returns `false` on error, with the last error set; the error report's
/// kind is:
/// - [`ErrorKind::PqHistoryTransactionInvalid`](error_report::ErrorKind::PqHistoryTransactionInvalid)
///   when a transaction of the reply cannot be parsed or is longer than the largest block.
/// - `Unclassified` when the lengths in `txs` do not add up to `tx_bytes_len`, a mined height is
///   above the largest block height, or storing a transaction fails.
///
/// In every case nothing of the reply is stored: the reply is parsed whole before the wallet is
/// opened, and stored in one database transaction.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `tx_bytes` must be valid for reads for `tx_bytes_len` bytes, and it must have an alignment of
///   `1`; it may be null when `tx_bytes_len` is zero.
/// - `txs` must be valid for reads for `txs_len` values of [`ffi::PqHistoryTransaction`], and it
///   must be properly aligned; it may be null when `txs_len` is zero.
/// - The memory referenced by `tx_bytes` and `txs` must not be mutated for the duration of the
///   function call.
/// - The total sizes `tx_bytes_len` and `txs_len * mem::size_of::<PqHistoryTransaction>()` must be
///   no larger than `isize::MAX`. See the safety documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_store_pq_history(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    tx_bytes: *const u8,
    tx_bytes_len: usize,
    txs: *const ffi::PqHistoryTransaction,
    txs_len: usize,
) -> bool {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let tx_bytes: &[u8] = if tx_bytes_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(tx_bytes, tx_bytes_len) }
        };
        let txs: &[ffi::PqHistoryTransaction] = if txs_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(txs, txs_len) }
        };
        let txs = txs
            .iter()
            .map(|tx| {
                Ok((
                    tx.tx_len,
                    pq_history::mined_height_from_ffi(tx.mined_height)?,
                ))
            })
            .collect::<Result<Vec<_>, pq_history::ReplyError>>()
            .map_err(pq_history::ReplyError::into_ffi_error)?;

        // Parsed in full before the wallet is opened, so that a malformed reply touches nothing.
        let reply = pq_history::read_reply(tx_bytes, &txs)
            .map_err(pq_history::ReplyError::into_ffi_error)?;
        if reply.is_empty() {
            return Ok(true);
        }
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        // One database transaction for the whole reply, so that a failure partway stores none of
        // it, and the reply is written once instead of once per transaction.
        db_data.transactionally::<_, _, SqliteClientError>(|wdb| {
            pq_history::store_history(&network, wdb, reply)
        })?;
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Detects notes with corrupt witnesses, and adds the block ranges corresponding to the corrupt
/// ranges to the scan queue so that the ordinary scanning process will re-scan these ranges to fix
/// the corruption in question.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_fix_witnesses(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
) {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let corrupt_ranges = db_data.check_witnesses()?;
        if let Some(nel_ranges) = NonEmpty::from_vec(corrupt_ranges) {
            db_data.queue_rescans(nel_ranges, ScanPriority::FoundNote)?;
        }

        Ok(())
    });
    unwrap_exc_or_null(res)
}

//
// Tor support
//

/// Creates a Tor runtime.
///
/// # Safety
///
/// - `tor_dir` must be non-null and valid for reads for `tor_dir_len` bytes, and it must
///   have an alignment of `1`. Its contents must be a string representing a valid system
///   path in the operating system's preferred representation.
/// - The memory referenced by `tor_dir` must not be mutated for the duration of the
///   function call.
/// - The total size `tor_dir_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_tor_runtime`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_create_tor_runtime(
    tor_dir: *const u8,
    tor_dir_len: usize,
) -> *mut TorRuntime {
    let res = catch_panic(|| {
        let tor_dir = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(tor_dir, tor_dir_len)
        }));

        // iOS apps are run in sandboxes, so we can rely on them for enforcing that only
        // the app can access its Tor data.
        #[cfg(target_os = "ios")]
        let dangerously_trust_everyone = true;

        // On other platforms, have Tor manage its own file permissions.
        #[cfg(not(target_os = "ios"))]
        let dangerously_trust_everyone = false;

        let tor = crate::tor::TorRuntime::create(tor_dir, dangerously_trust_everyone)?;

        Ok(Box::into_raw(Box::new(tor)))
    });
    unwrap_exc_or_null(res)
}

/// Frees a Tor runtime.
///
/// # Safety
///
/// - If `ptr` is non-null, it must be a pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_free_tor_runtime(ptr: *mut TorRuntime) {
    if !ptr.is_null() {
        let s: Box<TorRuntime> = unsafe { Box::from_raw(ptr) };
        drop(s);
    }
}

/// Returns a new isolated `TorRuntime` handle.
///
/// The two `TorRuntime`s will share internal state and configuration, but their streams
/// will never share circuits with one another.
///
/// Use this method when you want separate parts of your program to each have a
/// `TorRuntime` handle, but where you don't want their activities to be linkable to one
/// another over the Tor network.
///
/// Calling this method is usually preferable to creating a completely separate
/// `TorRuntime` instance, since it can share its internals with the existing `TorRuntime`.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - Call [`zcashlc_free_tor_runtime`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_isolated_client(
    tor_runtime: *mut TorRuntime,
) -> *mut TorRuntime {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let isolated_client = tor_runtime.isolated_client();

        Ok(Box::into_raw(Box::new(isolated_client)))
    });
    unwrap_exc_or_null(res)
}

/// Changes the client's current dormant mode, putting background tasks to sleep or waking
/// them up as appropriate.
///
/// This can be used to conserve CPU usage if you aren’t planning on using the client for
/// a while, especially on mobile platforms.
///
/// See the [`ffi::TorDormantMode`] documentation for more details.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_set_dormant(
    tor_runtime: *mut TorRuntime,
    mode: ffi::TorDormantMode,
) -> bool {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        tor_runtime.set_dormant(mode);

        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Makes an HTTP GET request over Tor.
///
/// `retry_limit` is the maximum number of times that a failed request should be retried.
/// You can disable retries by setting this to 0.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - `url` must be non-null and must point to a null-terminated UTF-8 string.
/// - `headers` must be non-null and valid for reads for
///   `headers_len * size_of::<ffi::HttpRequestHeader>()` bytes, and it must be properly
///   aligned. This means in particular:
///   - The entire memory range of this slice must be contained within a single allocated
///     object! Slices can never span across multiple allocated objects.
///   - `headers` must be non-null and aligned even for zero-length slices.
/// - `headers` must point to `headers_len` consecutive properly initialized values of
///   type `ffi::HttpRequestHeader`.
/// - The memory referenced by `headers` must not be mutated for the duration of the function
///   call.
/// - The total size `headers_len * size_of::<ffi::HttpRequestHeader>()` of the slice must
///   be no larger than `isize::MAX`, and adding that size to `headers` must not "wrap
///   around" the address space.  See the safety documentation of pointer::offset.
/// - Call [`zcashlc_free_http_response_bytes`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_get(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    retry_limit: u8,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_get_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            retry_limit,
            None,
            None,
        )
    }
}

/// Makes an HTTP GET request over Tor with a whole-operation timeout.
///
/// `retry_limit` is the maximum number of times that a failed request should be retried.
/// You can disable retries by setting this to 0.
///
/// `timeout_ms` must be positive. It limits the whole request, including connecting, all request
/// attempts and retries, and response-body collection. If the deadline expires, this function
/// returns null and stores `Tor HTTP request timed out` in the thread-local error channel.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - `url` must be non-null and must point to a null-terminated UTF-8 string.
/// - `headers` must be non-null and valid for reads for
///   `headers_len * size_of::<ffi::HttpRequestHeader>()` bytes, and it must be properly
///   aligned. This means in particular:
///   - The entire memory range of this slice must be contained within a single allocated
///     object! Slices can never span across multiple allocated objects.
///   - `headers` must be non-null and aligned even for zero-length slices.
/// - `headers` must point to `headers_len` consecutive properly initialized values of
///   type `ffi::HttpRequestHeader`.
/// - The memory referenced by `headers` must not be mutated for the duration of the function
///   call.
/// - The total size `headers_len * size_of::<ffi::HttpRequestHeader>()` of the slice must
///   be no larger than `isize::MAX`, and adding that size to `headers` must not "wrap
///   around" the address space. See the safety documentation of pointer::offset.
/// - Call [`zcashlc_free_http_response_bytes`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_get_with_timeout(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    retry_limit: u8,
    timeout_ms: u64,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_get_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            retry_limit,
            Some(timeout_ms),
            None,
        )
    }
}

/// Makes an HTTP GET request over Tor with a bounded response size.
///
/// `max_bytes` is the maximum allowed response body size in bytes. The body is counted
/// incrementally as frames arrive, and the request is aborted as soon as the limit is exceeded.
///
/// # Safety
///
/// Same safety requirements as `zcashlc_tor_http_get`, plus:
/// - `max_bytes` must not exceed `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_get_bounded(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    retry_limit: u8,
    max_bytes: usize,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_get_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            retry_limit,
            None,
            Some(max_bytes),
        )
    }
}

/// Makes an HTTP POST request over Tor with a bounded response size.
///
/// `max_bytes` is the maximum allowed response body size in bytes. The body is counted
/// incrementally as frames arrive, and the request is aborted as soon as the limit is exceeded.
///
/// # Safety
///
/// Same safety requirements as `zcashlc_tor_http_post`, plus:
/// - `max_bytes` must not exceed `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_post_bounded(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    retry_limit: u8,
    max_bytes: usize,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_post_bounded_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            body,
            body_len,
            max_bytes,
            retry_limit,
            |res| {
                res.is_err()
                    .then_some(zcash_client_backend::tor::http::Retry::Same)
            },
        )
    }
}

/// Makes an HTTP POST request over Tor with a bounded response size, sent once: the retry rule
/// of [`zcashlc_tor_http_post_stream`] ([`retry_if_unsent`]), for a body that must never be
/// resent, such as a sealed OHTTP request.
///
/// `max_bytes` is as in [`zcashlc_tor_http_post_bounded`].
///
/// # Safety
///
/// Same safety requirements as `zcashlc_tor_http_post`, plus:
/// - `max_bytes` must not exceed `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_post_once_bounded(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    max_bytes: usize,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_post_bounded_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            body,
            body_len,
            max_bytes,
            TOR_HTTP_UNSENT_RETRIES,
            retry_if_unsent,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tor_http_post_bounded_impl(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    max_bytes: usize,
    retry_limit: u8,
    retry_filter: impl Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
) -> *mut ffi::HttpResponseBytes {
    set_tor_http_outcome(FfiTorHttpOutcome {
        kind: 3,
        ..Default::default()
    });
    let tor_runtime = AssertUnwindSafe(tor_runtime);
    let retry_filter = AssertUnwindSafe(retry_filter);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let url = unsafe { CStr::from_ptr(url).to_str()? }
            .try_into()
            .map_err(|e| anyhow!("Invalid URL: {e}"))?;

        let headers = unsafe { slice::from_raw_parts(headers, headers_len) }
            .iter()
            .map(|header| {
                anyhow::Ok((
                    unsafe { CStr::from_ptr(header.name) }.to_str()?,
                    unsafe { CStr::from_ptr(header.value) }.to_str()?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let body = unsafe { tor::http::post_body(body, body_len) };
        let retry_filter =
            |res: Result<http::StatusCode, &zcash_client_backend::tor::Error>| (*retry_filter)(res);

        let client = tor_runtime.client();
        let response = tor_runtime.runtime().block_on(tor_http_with_body_guard(
            max_bytes,
            retry_filter,
            |guard| async move {
                client
                    .http_post(
                        url,
                        |builder| {
                            headers.iter().fold(builder, |builder, (key, value)| {
                                builder.header(*key, *value)
                            })
                        },
                        body,
                        |body| guard.parse_get(body, false),
                        retry_limit,
                        |res| guard.filter(res),
                    )
                    .await
            },
        ))?;

        ffi::HttpResponseBytes::from_rust(response)
    });
    if res.is_ok() {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 0;
        set_tor_http_outcome(outcome);
    }
    unwrap_exc_or_null(res)
}

unsafe fn tor_http_get_impl(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    retry_limit: u8,
    timeout_ms: Option<u64>,
    max_bytes: Option<usize>,
) -> *mut ffi::HttpResponseBytes {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    set_tor_http_outcome(FfiTorHttpOutcome {
        kind: 3,
        ..Default::default()
    });
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        if timeout_ms == Some(0) {
            anyhow::bail!("Tor HTTP timeout must be positive");
        }

        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let url = unsafe { CStr::from_ptr(url).to_str()? }
            .try_into()
            .map_err(|e| anyhow!("Invalid URL: {e}"))?;

        let headers = unsafe { slice::from_raw_parts(headers, headers_len) }
            .iter()
            .map(|header| {
                anyhow::Ok((
                    unsafe { CStr::from_ptr(header.name) }.to_str()?,
                    unsafe { CStr::from_ptr(header.value) }.to_str()?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let request_headers = |builder: http::request::Builder| {
            headers.iter().fold(builder, |builder, (key, value)| {
                builder.header(*key, *value)
            })
        };
        let max_response_bytes = max_bytes.unwrap_or(TOR_HTTP_MAX_RESPONSE_BYTES);
        let retry_filter = |res: Result<http::StatusCode, &zcash_client_backend::tor::Error>| {
            #[cfg(test)]
            crate::tor::http::network_tests::observe_retry(
                res.as_ref().map(|status| status.as_u16()).map_err(|_| ()),
            );
            res.is_err()
                .then_some(zcash_client_backend::tor::http::Retry::Same)
        };

        let client = tor_runtime.client();
        let response = tor_runtime.runtime().block_on(tor_http_get_response(
            max_response_bytes,
            timeout_ms,
            retry_filter,
            |guard, explicit_deadline| async move {
                client
                    .http_get(
                        url,
                        request_headers,
                        |body| guard.parse_get(body, explicit_deadline),
                        retry_limit,
                        |res| guard.filter(res),
                    )
                    .await
            },
        ))?;

        ffi::HttpResponseBytes::from_rust(response)
    });
    if res.is_ok() {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 0;
        set_tor_http_outcome(outcome);
    }
    unwrap_exc_or_null(res)
}

/// Structured result of a bounded Tor HTTP operation. HTTP rejection metadata remains
/// available even when reading its body fails. Kind: 0 success, 1 deadline, 2 transport,
/// 3 configuration, 4 size limit, 5 inconclusive. No error text is used for classification.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FfiTorHttpOutcome {
    pub kind: u32,
    pub http_status: u16,
    pub retry_not_before_ns: u64,
}

thread_local! {
    static TOR_HTTP_OUTCOME: std::cell::Cell<FfiTorHttpOutcome> = const {
        std::cell::Cell::new(FfiTorHttpOutcome { kind: 5, http_status: 0, retry_not_before_ns: 0 })
    };
}

fn set_tor_http_outcome(outcome: FfiTorHttpOutcome) {
    TOR_HTTP_OUTCOME.set(outcome);
}

/// Typed provenance of the immediately preceding Tor HTTP call on this thread.
/// Read before any other HTTP FFI call. Legacy signatures, errors and retry policies are unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_tor_http_last_outcome() -> FfiTorHttpOutcome {
    TOR_HTTP_OUTCOME.get()
}

fn tor_http_error_outcome(
    error: &zcash_client_backend::tor::Error,
    status: u16,
) -> FfiTorHttpOutcome {
    use zcash_client_backend::tor::Error;
    let kind = match error {
        Error::Http(HttpError::NonHttpUrl | HttpError::Http(_)) | Error::MissingTorDirectory => 3,
        Error::Http(HttpError::Timeout(_)) => 1,
        Error::Http(HttpError::Json(_) | HttpError::Spawn(_)) => 5,
        _ => 2,
    };
    FfiTorHttpOutcome {
        kind,
        http_status: status,
        retry_not_before_ns: 0,
    }
}

fn retry_not_before_ns(status: u16, value: Option<&str>, observed_at_ns: u64) -> u64 {
    if status != 429 {
        return 0;
    }
    let seconds = value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(30)
        .min(120);
    observed_at_ns.saturating_add(seconds.saturating_mul(1_000_000_000))
}

fn http_head_outcome(parts: &http::response::Parts, observed_at_ns: u64) -> FfiTorHttpOutcome {
    FfiTorHttpOutcome {
        kind: 0,
        http_status: parts.status.as_u16(),
        retry_not_before_ns: retry_not_before_ns(
            parts.status.as_u16(),
            parts
                .headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok()),
            observed_at_ns,
        ),
    }
}

fn note_tor_http_error(
    error: zcash_client_backend::tor::Error,
    status: u16,
) -> zcash_client_backend::tor::Error {
    let mut outcome = tor_http_error_outcome(&error, status);
    let previous = zcashlc_tor_http_last_outcome();
    if previous.http_status == status {
        outcome.retry_not_before_ns = previous.retry_not_before_ns;
    }
    set_tor_http_outcome(outcome);
    error
}

async fn tor_http_classified_response<R, Fut, B>(
    max_bytes: usize,
    timeout_ms: u64,
    retry_filter: R,
    request: impl FnOnce(TorHttpBodyGuard<R>) -> Fut,
) -> (
    anyhow::Result<http::Response<bytes::Bytes>>,
    FfiTorHttpOutcome,
)
where
    R: Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
    Fut: std::future::Future<
            Output = Result<http::Response<TorHttpGetBody<B>>, zcash_client_backend::tor::Error>,
        >,
    B: BodyExt<Data = bytes::Bytes> + Unpin,
    HttpError: From<B::Error>,
{
    let mut outcome = FfiTorHttpOutcome::default();
    let operation = async {
        let guard = TorHttpBodyGuard {
            status: std::sync::Arc::new(SeenStatus::default()),
            max_bytes,
            retry_filter,
        };
        let head = guard.status.clone();
        let response = request(guard).await.map_err(|error| {
            outcome.kind = tor_http_error_outcome(&error, 0).kind;
            error
        })?;
        let (parts, body) = response.into_parts();
        outcome = http_head_outcome(
            &parts,
            head.observed_at_ns
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        let limit = if parts.status.is_success() {
            max_bytes
        } else {
            TOR_HTTP_MAX_ERROR_BODY_BYTES
        };
        let body = match body {
            TorHttpGetBody::Incoming(body) => collect_http_response_body_limited(body, limit)
                .await
                .inspect_err(|_| outcome.kind = 2)?,
            TorHttpGetBody::Legacy { .. } => {
                unreachable!("classified calls use the explicit native deadline")
            }
        };
        if body.is_none() && parts.status.is_success() {
            outcome.kind = 4;
        }
        within_response_limit(http::Response::from_parts(parts, body))
    };
    let result = with_http_timeout(timeout_ms, operation).await;
    if let Err(error) = &result {
        if error.is::<crate::tor::http::HttpDeadline>() {
            outcome.kind = 1;
        } else if outcome.kind == 0 {
            outcome.kind = 3;
        }
    }
    (result, outcome)
}

/// Makes a bounded, deadline-limited Tor POST with the existing unsent-only retry rule.
///
/// # Safety
/// The runtime, URL, headers and body follow `zcashlc_tor_http_post_once_bounded`'s
/// ownership rules. `outcome` must point to writable storage for one FfiTorHttpOutcome.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_post_once_with_timeout(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    max_bytes: usize,
    timeout_ms: u64,
    outcome: *mut FfiTorHttpOutcome,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_classified_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            Some((body, body_len)),
            0,
            max_bytes,
            timeout_ms,
            outcome,
        )
    }
}

/// The bounded GET's additive structured-outcome companion; legacy GET APIs are unchanged.
///
/// # Safety
/// Same ownership rules as `zcashlc_tor_http_get_with_timeout`. `outcome` must point
/// to writable storage for one FfiTorHttpOutcome. `max_bytes` must not exceed isize::MAX.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_get_classified_with_timeout(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    retry_limit: u8,
    max_bytes: usize,
    timeout_ms: u64,
    outcome: *mut FfiTorHttpOutcome,
) -> *mut ffi::HttpResponseBytes {
    unsafe {
        tor_http_classified_impl(
            tor_runtime,
            url,
            headers,
            headers_len,
            None,
            retry_limit,
            max_bytes,
            timeout_ms,
            outcome,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tor_http_classified_impl(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    post: Option<(*const u8, usize)>,
    retry_limit: u8,
    max_bytes: usize,
    timeout_ms: u64,
    outcome: *mut FfiTorHttpOutcome,
) -> *mut ffi::HttpResponseBytes {
    let tor_runtime = AssertUnwindSafe(tor_runtime);
    let res = catch_panic(|| {
        let outcome =
            unsafe { outcome.as_mut() }.ok_or_else(|| anyhow!("Missing Tor HTTP outcome"))?;
        *outcome = FfiTorHttpOutcome {
            kind: 3,
            ..Default::default()
        };
        anyhow::ensure!(timeout_ms > 0, "Tor HTTP timeout must be positive");
        anyhow::ensure!(
            max_bytes <= isize::MAX as usize,
            "Invalid Tor HTTP response bound"
        );
        let runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;
        anyhow::ensure!(!url.is_null(), "A URL is required");
        let url = unsafe { CStr::from_ptr(url) }
            .to_str()?
            .parse::<http::Uri>()?;
        anyhow::ensure!(
            matches!(url.scheme_str(), Some("http" | "https")),
            "An HTTP URL is required"
        );
        anyhow::ensure!(
            headers_len == 0 || !headers.is_null(),
            "Headers are required"
        );
        let headers = if headers_len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(headers, headers_len) }
        };
        let headers = headers
            .iter()
            .map(|header| {
                anyhow::ensure!(
                    !header.name.is_null() && !header.value.is_null(),
                    "Invalid HTTP header"
                );
                Ok((
                    http::header::HeaderName::from_bytes(
                        unsafe { CStr::from_ptr(header.name) }.to_bytes(),
                    )?,
                    http::header::HeaderValue::from_bytes(
                        unsafe { CStr::from_ptr(header.value) }.to_bytes(),
                    )?,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let add_headers = |builder: http::request::Builder| {
            headers.iter().fold(builder, |builder, (name, value)| {
                builder.header(name, value)
            })
        };
        let client = runtime.client();
        let (result, evidence) = if let Some((body, length)) = post {
            anyhow::ensure!(length == 0 || !body.is_null(), "A request body is required");
            let body = unsafe { tor::http::post_body(body, length) };
            runtime.runtime().block_on(tor_http_classified_response(
                max_bytes,
                timeout_ms,
                retry_if_unsent,
                |guard| async move {
                    client
                        .http_post(
                            url,
                            add_headers,
                            body,
                            |body| guard.parse_get(body, true),
                            TOR_HTTP_UNSENT_RETRIES,
                            |result| guard.filter(result),
                        )
                        .await
                },
            ))
        } else {
            runtime.runtime().block_on(tor_http_classified_response(
                max_bytes,
                timeout_ms,
                |result: Result<http::StatusCode, &zcash_client_backend::tor::Error>| {
                    result
                        .is_err()
                        .then_some(zcash_client_backend::tor::http::Retry::Same)
                },
                |guard| async move {
                    client
                        .http_get(
                            url,
                            add_headers,
                            |body| guard.parse_get(body, true),
                            retry_limit,
                            |result| guard.filter(result),
                        )
                        .await
                },
            ))
        };
        *outcome = evidence;
        ffi::HttpResponseBytes::from_rust(result?)
    });
    unwrap_exc_or_null(res)
}

/// Upper bound on a Tor HTTP response body, equal to `OHTTPTransport.maxRelayResponseBytes`
/// (256 MiB sealed OHTTP response + 1 MiB framing overhead). The largest legitimate body on
/// these calls is an OHTTP relay response; Sapling parameters (~48 MB) stay well below it.
const TOR_HTTP_MAX_RESPONSE_BYTES: usize = (256 * 1024 * 1024) + (1024 * 1024);

/// Bound on a non-2xx Tor HTTP response body (an error page), whatever the caller's limit; equal to
/// `OHTTPTransport.maxErrorBodyBytes` on the clearnet path.
const TOR_HTTP_MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The status of the last response the retry filter saw. `zcash_client_backend` hands the body
/// collector the body only, but calls the retry filter with every response's status first, the
/// final one included, so the collector can pick its bound from the status through this.
#[derive(Default)]
struct SeenStatus {
    code: std::sync::atomic::AtomicU16,
    observed_at_ns: std::sync::atomic::AtomicU64,
}

impl SeenStatus {
    fn see(&self, res: &Result<http::StatusCode, &zcash_client_backend::tor::Error>) {
        let code = res.as_ref().map_or(0, |status| status.as_u16());
        self.code.store(code, std::sync::atomic::Ordering::Relaxed);
        self.observed_at_ns.store(
            slipstream_core::transport_health::monotonic_time_nanoseconds(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// `max_bytes` for a 2xx answer (or when no status was seen), the fixed
    /// [`TOR_HTTP_MAX_ERROR_BODY_BYTES`] for any other status.
    fn body_limit(&self, max_bytes: usize) -> usize {
        match self.code.load(std::sync::atomic::Ordering::Relaxed) {
            0 | 200..=299 => max_bytes,
            _ => TOR_HTTP_MAX_ERROR_BODY_BYTES,
        }
    }
}

/// The response-body guard of a Tor HTTP call: the `retry_filter` and `parse_response` arguments
/// every `zcashlc_tor_http_*` call hands `zcash_client_backend`, wired to one [`SeenStatus`].
///
/// The crate's `http_request` calls `retry_filter` with every response's status, the final one
/// included, and only then hands that response's body to `parse_response`: [`Self::filter`]
/// records the original head time. The parser returns the body immediately; collection
/// below keeps that head metadata and the original body deadline. Backend retries finish
/// before parse_response, so relocating body collection cannot change dispatch counts.
struct TorHttpBodyGuard<R> {
    status: std::sync::Arc<SeenStatus>,
    max_bytes: usize,
    retry_filter: R,
}

impl<R> TorHttpBodyGuard<R>
where
    R: Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
{
    /// The crate's `retry_filter`: records the attempt's status, then applies the caller's retry
    /// policy to it.
    fn filter(
        &self,
        res: Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry> {
        self.status.see(&res);
        (self.retry_filter)(res)
    }
}

enum TorHttpGetBody<B> {
    Incoming(B),
    Legacy {
        body: B,
        deadline: tokio::time::Instant,
        limit: usize,
    },
}

impl<R> TorHttpBodyGuard<R>
where
    R: Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
{
    async fn parse_get<B>(
        &self,
        body: B,
        explicit_deadline: bool,
    ) -> Result<TorHttpGetBody<B>, zcash_client_backend::tor::Error>
    where
        B: BodyExt<Data = bytes::Bytes> + Unpin,
        HttpError: From<B::Error>,
    {
        if explicit_deadline {
            // Return immediately from the backend's parser: its 60s timer must not own
            // a body whose caller supplied a longer total deadline.
            Ok(TorHttpGetBody::Incoming(body))
        } else {
            // Preserve the backend's 60s response-body deadline from parser admission.
            // Returning the unread body keeps authenticated headers available on body failure.
            Ok(TorHttpGetBody::Legacy {
                body,
                deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(60),
                limit: self.status.body_limit(self.max_bytes),
            })
        }
    }
}

/// GET's parser boundary and total timer, shared by the native entry point and local transport tests.
async fn tor_http_get_response<R, Fut, B>(
    max_bytes: usize,
    timeout_ms: Option<u64>,
    retry_filter: R,
    request: impl FnOnce(TorHttpBodyGuard<R>, bool) -> Fut,
) -> anyhow::Result<http::Response<bytes::Bytes>>
where
    R: Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
    Fut: std::future::Future<
            Output = Result<http::Response<TorHttpGetBody<B>>, zcash_client_backend::tor::Error>,
        >,
    B: BodyExt<Data = bytes::Bytes> + Unpin,
    HttpError: From<B::Error>,
{
    let operation = async {
        let guard = TorHttpBodyGuard {
            status: std::sync::Arc::new(SeenStatus::default()),
            max_bytes,
            retry_filter,
        };
        let status = guard.status.clone();
        let (parts, body) = request(guard, timeout_ms.is_some())
            .await
            .map_err(|error| {
                note_tor_http_error(
                    error,
                    status.code.load(std::sync::atomic::Ordering::Relaxed),
                )
            })?
            .into_parts();
        set_tor_http_outcome(http_head_outcome(
            &parts,
            status
                .observed_at_ns
                .load(std::sync::atomic::Ordering::Relaxed),
        ));
        let limit = if parts.status.is_success() {
            max_bytes
        } else {
            TOR_HTTP_MAX_ERROR_BODY_BYTES
        };
        let collected = match body {
            TorHttpGetBody::Incoming(body) => collect_http_response_body_limited(body, limit).await,
            TorHttpGetBody::Legacy {
                body,
                deadline,
                limit,
            } => tokio::time::timeout_at(deadline, collect_http_response_body_limited(body, limit))
                .await
                .unwrap_or_else(|_| {
                    Err(HttpError::Timeout(
                        zcash_client_backend::tor::http::TimeoutPhase::ResponseBody,
                    )
                    .into())
                }),
        };
        let body = collected.map_err(|error| note_tor_http_error(error, parts.status.as_u16()))?;
        within_response_limit(http::Response::from_parts(parts, body))
    };
    let result = match timeout_ms {
        Some(timeout_ms) => with_http_timeout(timeout_ms, operation).await,
        None => operation.await,
    };
    if result
        .as_ref()
        .err()
        .is_some_and(|error| error.is::<crate::tor::http::HttpDeadline>())
    {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 1;
        set_tor_http_outcome(outcome);
    }
    result
}

/// Runs one Tor HTTP request with the response-body guard shared by every `zcashlc_tor_http_*`
/// call. `request` makes the call on `zcash_client_backend` with the guard it is given: it passes
/// [`TorHttpBodyGuard::filter`] as the crate's `retry_filter` and [`TorHttpBodyGuard::parse_get`]
/// as its `parse_response`, and returns the crate's response. A body that ran past its bound
/// ([`collect_http_response_body_limited`] returned `None`) comes back as an empty body for a
/// non-2xx answer and as an error for a 2xx one ([`within_response_limit`]).
async fn tor_http_with_body_guard<R, Fut, B>(
    max_bytes: usize,
    retry_filter: R,
    request: impl FnOnce(TorHttpBodyGuard<R>) -> Fut,
) -> anyhow::Result<http::Response<bytes::Bytes>>
where
    R: Fn(
        Result<http::StatusCode, &zcash_client_backend::tor::Error>,
    ) -> Option<zcash_client_backend::tor::http::Retry>,
    Fut: std::future::Future<
            Output = Result<http::Response<TorHttpGetBody<B>>, zcash_client_backend::tor::Error>,
        >,
    B: BodyExt<Data = bytes::Bytes> + Unpin,
    HttpError: From<B::Error>,
{
    tor_http_get_response(max_bytes, None, retry_filter, |guard, _| request(guard)).await
}

/// Reads a response body, counting bytes as frames arrive. Returns `Ok(None)` as soon as the
/// body exceeds `max_bytes`, without reading the rest, so a hostile relay or server cannot
/// make the device buffer an unbounded response.
async fn collect_http_response_body_limited<B>(
    body: B,
    max_bytes: usize,
) -> Result<Option<bytes::Bytes>, zcash_client_backend::tor::Error>
where
    B: BodyExt<Data = bytes::Bytes> + Unpin,
    HttpError: From<B::Error>,
{
    #[cfg(test)]
    crate::tor::http::network_tests::observe_body(max_bytes);
    Ok(collect_body_limited(body, max_bytes)
        .await
        .map_err(HttpError::from)?)
}

async fn collect_body_limited<B, E>(
    mut body: B,
    max_bytes: usize,
) -> Result<Option<bytes::Bytes>, E>
where
    B: BodyExt<Data = bytes::Bytes, Error = E> + Unpin,
{
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame?;
        if let Some(data) = frame.data_ref() {
            if data.len() > max_bytes - out.len() {
                return Ok(None);
            }
            out.extend_from_slice(data);
        }
    }
    Ok(Some(bytes::Bytes::from(out)))
}

/// Fails the call when [`collect_http_response_body_limited`] stopped at the size limit, unless the
/// answer is a non-2xx one (an error page): that answer stands by its status, and is returned with an
/// empty body, as the Swift clearnet reader returns one it cut at its 64 KiB guard. The collector
/// reads a non-2xx body up to [`TOR_HTTP_MAX_ERROR_BODY_BYTES`] only ([`SeenStatus`]).
fn within_response_limit(
    response: http::Response<Option<bytes::Bytes>>,
) -> anyhow::Result<http::Response<bytes::Bytes>> {
    let (parts, body) = response.into_parts();
    let body = match body {
        Some(body) => body,
        None if !parts.status.is_success() => bytes::Bytes::new(),
        None => {
            set_tor_http_outcome(FfiTorHttpOutcome {
                kind: 4,
                http_status: parts.status.as_u16(),
                retry_not_before_ns: 0,
            });
            anyhow::bail!("Tor HTTP response body exceeds {TOR_HTTP_MAX_RESPONSE_BYTES} bytes");
        }
    };
    Ok(http::Response::from_parts(parts, body))
}

/// Makes an HTTP POST request over Tor.
///
/// `retry_limit` is the maximum number of times that a failed request should be retried.
/// You can disable retries by setting this to 0.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - `url` must be non-null and must point to a null-terminated UTF-8 string.
/// - `headers` must be non-null and valid for reads for
///   `headers_len * size_of::<ffi::HttpRequestHeader>()` bytes, and it must be properly
///   aligned. This means in particular:
///   - The entire memory range of this slice must be contained within a single allocated
///     object! Slices can never span across multiple allocated objects.
///   - `headers` must be non-null and aligned even for zero-length slices.
/// - `headers` must point to `headers_len` consecutive properly initialized values of
///   type `ffi::HttpRequestHeader`.
/// - The memory referenced by `headers` must not be mutated for the duration of the function
///   call.
/// - The total size `headers_len * size_of::<ffi::HttpRequestHeader>()` of the slice must
///   be no larger than `isize::MAX`, and adding that size to `headers` must not "wrap
///   around" the address space.  See the safety documentation of pointer::offset.
/// - `body` must be non-null and valid for reads for `body_len` bytes, and it must have
///   an alignment of `1`.
/// - The memory referenced by `body` must not be mutated for the duration of the function
///   call.
/// - The total size `body_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_http_response_bytes`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_post(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    retry_limit: u8,
) -> *mut ffi::HttpResponseBytes {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    set_tor_http_outcome(FfiTorHttpOutcome {
        kind: 3,
        ..Default::default()
    });
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let url = unsafe { CStr::from_ptr(url).to_str()? }
            .try_into()
            .map_err(|e| anyhow!("Invalid URL: {e}"))?;

        let headers = unsafe { slice::from_raw_parts(headers, headers_len) }
            .iter()
            .map(|header| {
                anyhow::Ok((
                    unsafe { CStr::from_ptr(header.name) }.to_str()?,
                    unsafe { CStr::from_ptr(header.value) }.to_str()?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let body = unsafe { tor::http::post_body(body, body_len) };
        let retry_filter = |res: Result<http::StatusCode, &zcash_client_backend::tor::Error>| {
            res.is_err()
                .then_some(zcash_client_backend::tor::http::Retry::Same)
        };

        let client = tor_runtime.client();
        let response = tor_runtime.runtime().block_on(tor_http_with_body_guard(
            TOR_HTTP_MAX_RESPONSE_BYTES,
            retry_filter,
            |guard| async move {
                client
                    .http_post(
                        url,
                        |builder| {
                            headers.iter().fold(builder, |builder, (key, value)| {
                                builder.header(*key, *value)
                            })
                        },
                        body,
                        |body| guard.parse_get(body, false),
                        retry_limit,
                        |res| guard.filter(res),
                    )
                    .await
            },
        ))?;

        ffi::HttpResponseBytes::from_rust(response)
    });
    if res.is_ok() {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 0;
        set_tor_http_outcome(outcome);
    }
    unwrap_exc_or_null(res)
}

/// A response to an HTTP POST over Tor, read as it arrives.
///
/// Obtained from [`zcashlc_tor_http_post_stream`] and freed with
/// [`zcashlc_free_tor_http_stream`], which closes the stream.
pub struct TorHttpStream {
    retry_not_before_ns: u64,
    runtime: tor_rtcompat::PreferredRuntime,
    status: u16,
    headers: http::HeaderMap,
    body: http_body_util::combinators::UnsyncBoxBody<bytes::Bytes, HttpError>,
    read: usize,
    max_bytes: usize,
}

/// How often a request sent once ([`retry_if_unsent`]) tries again to reach the server.
const TOR_HTTP_UNSENT_RETRIES: u8 = 2;

/// Whether `error` came before any of the request was sent: opening the Tor stream (the only
/// arti call of a request) or the TLS session to the server. Trying again then cannot replay it.
fn failed_before_sending(error: &zcash_client_backend::tor::Error) -> bool {
    use zcash_client_backend::tor::{
        Error,
        http::{HttpError, TimeoutPhase},
    };
    matches!(
        error,
        Error::Tor(_)
            | Error::Http(HttpError::Timeout(TimeoutPhase::Connect))
            | Error::Http(HttpError::Tls(_))
    )
}

/// The retry rule of a request that must never be resent: a new isolated circuit when it failed
/// before any of it was sent ([`failed_before_sending`]), no retry otherwise, whatever the answer.
fn retry_if_unsent(
    res: Result<http::StatusCode, &zcash_client_backend::tor::Error>,
) -> Option<zcash_client_backend::tor::http::Retry> {
    match res {
        Err(e) if failed_before_sending(e) => {
            Some(zcash_client_backend::tor::http::Retry::Isolated)
        }
        _ => None,
    }
}

/// [`zcashlc_tor_http_stream_next`] returned body bytes.
const TOR_HTTP_STREAM_DATA: u8 = 0;
/// [`zcashlc_tor_http_stream_next`] waited and no body bytes came.
const TOR_HTTP_STREAM_PENDING: u8 = 1;
/// [`zcashlc_tor_http_stream_next`]: the body has ended.
const TOR_HTTP_STREAM_END: u8 = 2;

/// Makes an HTTP POST request over Tor and returns as soon as the response head has arrived,
/// with the body still to be read by [`zcashlc_tor_http_stream_next`].
///
/// The request is sent once: never resent, since a resent body may be a replay. Only a failure
/// to open the Tor stream or the TLS session to the server, before any of the request has left
/// the device, is tried again, twice at most, each time on a new isolated circuit. The client's
/// connect and request timeouts bound the wait for the head; the body has no overall deadline,
/// the caller decides how long it reads. The body may be at most `max_bytes` long: a read
/// beyond it fails.
///
/// Returns null on failure; the result is freed with [`zcashlc_free_tor_http_stream`].
///
/// # Safety
///
/// Same safety requirements as `zcashlc_tor_http_post`, plus:
/// - `max_bytes` must not exceed `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_post_stream(
    tor_runtime: *mut TorRuntime,
    url: *const c_char,
    headers: *const ffi::HttpRequestHeader,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
    max_bytes: usize,
) -> *mut TorHttpStream {
    set_tor_http_outcome(FfiTorHttpOutcome {
        kind: 3,
        ..Default::default()
    });
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res =
        catch_panic(|| {
            let tor_runtime = unsafe { tor_runtime.as_mut() }
                .ok_or_else(|| anyhow!("A Tor runtime is required"))?;

            let url = unsafe { CStr::from_ptr(url).to_str()? }
                .try_into()
                .map_err(|e| anyhow!("Invalid URL: {e}"))?;

            let headers = unsafe { slice::from_raw_parts(headers, headers_len) }
                .iter()
                .map(|header| {
                    anyhow::Ok((
                        unsafe { CStr::from_ptr(header.name) }.to_str()?,
                        unsafe { CStr::from_ptr(header.value) }.to_str()?,
                    ))
                })
                .collect::<Result<Vec<_>, _>>()?;

            let body_data = if body_len == 0 {
                bytes::Bytes::new()
            } else {
                bytes::Bytes::copy_from_slice(unsafe { slice::from_raw_parts(body, body_len) })
            };

            let head = SeenStatus::default();
            let response =
                tor_runtime
                    .runtime()
                    .block_on(async {
                        tor_runtime
                    .client()
                    .http_post(
                        url,
                        |builder| {
                            headers.iter().fold(builder, |builder, (key, value)| {
                                builder.header(*key, *value)
                            })
                        },
                        http_body_util::Full::new(body_data),
                        |body| async move { Ok(body.map_err(HttpError::from).boxed_unsync()) },
                        TOR_HTTP_UNSENT_RETRIES,
                        |result| { head.see(&result); retry_if_unsent(result) },
                    )
                    .await
                    })
                    .map_err(|error| note_tor_http_error(error, 0))?;

            let (parts, body) = response.into_parts();
            set_tor_http_outcome(http_head_outcome(
                &parts,
                head.observed_at_ns
                    .load(std::sync::atomic::Ordering::Relaxed),
            ));
            Ok(Box::into_raw(Box::new(TorHttpStream {
                retry_not_before_ns: http_head_outcome(
                    &parts,
                    head.observed_at_ns
                        .load(std::sync::atomic::Ordering::Relaxed),
                )
                .retry_not_before_ns,
                runtime: tor_runtime.runtime().clone(),
                status: parts.status.as_u16(),
                headers: parts.headers,
                body,
                read: 0,
                max_bytes,
            })))
        });
    if res.is_ok() {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 0;
        set_tor_http_outcome(outcome);
    }
    unwrap_exc_or_null(res)
}

/// The status of the response `stream` reads.
///
/// # Safety
///
/// - `stream` must be a non-null pointer returned by [`zcashlc_tor_http_post_stream`] that has
///   not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_stream_status(stream: *const TorHttpStream) -> u16 {
    unsafe { stream.as_ref() }.map_or(0, |stream| stream.status)
}

/// The value of the response header `name` (NUL-terminated, case-insensitive) of `stream`, or
/// null when the response has none or it is not text. The string is freed with
/// `zcashlc_string_free`.
///
/// # Safety
///
/// - `stream` must be a non-null pointer returned by [`zcashlc_tor_http_post_stream`] that has
///   not been freed.
/// - `name` must be non-null and must point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_stream_header(
    stream: *const TorHttpStream,
    name: *const c_char,
) -> *mut c_char {
    let stream = AssertUnwindSafe(stream);

    let res = catch_panic(|| {
        let stream =
            unsafe { stream.as_ref() }.ok_or_else(|| anyhow!("A Tor HTTP stream is required"))?;
        let name = unsafe { CStr::from_ptr(name) }.to_str()?;
        match stream
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
        {
            Some(value) => Ok(CString::new(value)?.into_raw()),
            None => Ok(std::ptr::null_mut()),
        }
    });
    unwrap_exc_or_null(res)
}

/// Waits up to `wait_ms` milliseconds for the next body bytes of `stream`.
///
/// Sets `*state` to 0 and returns the bytes when some came, to 1 with an empty slice when none
/// came in time (the stream is still open), and to 2 with an empty slice when the body has
/// ended. Returns null on failure (the connection broke or a 2xx body went beyond its limit);
/// the stream must then only be freed. A non-2xx body ends at 64 KiB: the read that reaches that
/// size returns its bytes with state 2, and no further frame is awaited. The result is freed
/// with `zcashlc_free_boxed_slice`.
///
/// # Safety
///
/// - `stream` must be a non-null pointer returned by [`zcashlc_tor_http_post_stream`] that has
///   not been freed, and must not be passed to two calls at the same time.
/// - `state` must be non-null and valid for writes of one byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_http_stream_next(
    stream: *mut TorHttpStream,
    wait_ms: u64,
    state: *mut u8,
) -> *mut ffi::BoxedSlice {
    set_tor_http_outcome(FfiTorHttpOutcome {
        kind: 3,
        ..Default::default()
    });
    let stream = AssertUnwindSafe(stream);
    let state = AssertUnwindSafe(state);

    let res = catch_panic(|| {
        let stream =
            unsafe { stream.as_mut() }.ok_or_else(|| anyhow!("A Tor HTTP stream is required"))?;
        let state =
            unsafe { state.as_mut() }.ok_or_else(|| anyhow!("A stream state is required"))?;

        let TorHttpStream {
            retry_not_before_ns,
            runtime,
            status,
            body,
            read,
            max_bytes,
            ..
        } = stream;
        let is_error = *status < 200 || *status >= 300;
        let effective_limit = if is_error {
            TOR_HTTP_MAX_ERROR_BODY_BYTES
        } else {
            *max_bytes
        };
        if is_error && *read >= effective_limit {
            // An error body that has reached the 64 KiB guard has ended: no further frame is
            // awaited, so a peer that pauses at the cap cannot hold the classifier back.
            *state = TOR_HTTP_STREAM_END;
            return Ok(ffi::BoxedSlice::none());
        }
        let next = runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_millis(wait_ms), body.frame()).await
        });
        match next {
            Err(_) => {
                *state = TOR_HTTP_STREAM_PENDING;
                Ok(ffi::BoxedSlice::none())
            }
            Ok(None) => {
                *state = TOR_HTTP_STREAM_END;
                Ok(ffi::BoxedSlice::none())
            }
            Ok(Some(frame)) => {
                let frame = frame.map_err(|error| {
                    set_tor_http_outcome(FfiTorHttpOutcome {
                        kind: 2,
                        http_status: *status,
                        retry_not_before_ns: *retry_not_before_ns,
                    });
                    error
                })?;
                match frame.into_data() {
                    Ok(data) if !data.is_empty() => {
                        let remaining = effective_limit.saturating_sub(*read);
                        if data.len() > remaining && !is_error {
                            // A success body past the caller's ceiling fails the call: the
                            // client must not accept a truncated sealed response.
                            set_tor_http_outcome(FfiTorHttpOutcome {
                                kind: 4,
                                http_status: *status,
                                retry_not_before_ns: *retry_not_before_ns,
                            });
                            return Err(anyhow!(
                                "Tor HTTP response body exceeds {max_bytes} bytes"
                            ));
                        }
                        if is_error && data.len() >= remaining {
                            // An error body (non-2xx) ends at the 64 KiB guard: return the bytes
                            // up to the cap and mark END in the same call, also when a frame fills
                            // the cap exactly, so the status and headers reach the classifier (key
                            // refetch on 400/422, HTTP status on 429/503) without waiting for a
                            // frame that may never come, and without a size error (ZIP #10).
                            let truncated = &data[..remaining];
                            *read += truncated.len();
                            *state = TOR_HTTP_STREAM_END;
                            Ok(ffi::BoxedSlice::some(truncated.to_vec()))
                        } else {
                            *read += data.len();
                            *state = TOR_HTTP_STREAM_DATA;
                            Ok(ffi::BoxedSlice::some(data.to_vec()))
                        }
                    }
                    _ => {
                        *state = TOR_HTTP_STREAM_PENDING;
                        Ok(ffi::BoxedSlice::none())
                    }
                }
            }
        }
    });
    if res.is_ok() {
        let mut outcome = zcashlc_tor_http_last_outcome();
        outcome.kind = 0;
        set_tor_http_outcome(outcome);
    }
    unwrap_exc_or_null(res)
}

/// Frees a [`TorHttpStream`], closing it if its body has not ended.
///
/// # Safety
///
/// - `stream` must be null or a pointer returned by [`zcashlc_tor_http_post_stream`] that has
///   not been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_free_tor_http_stream(stream: *mut TorHttpStream) {
    if !stream.is_null() {
        drop(unsafe { Box::from_raw(stream) });
    }
}

/// Fetches the current ZEC-USD exchange rate over Tor.
///
/// The result is a [`Decimal`] struct containing the fields necessary to construct an
/// [`NSDecimalNumber`](https://developer.apple.com/documentation/foundation/nsdecimalnumber/1416003-init).
///
/// Returns a negative value on error.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_exchange_rate_usd(
    tor_runtime: *mut TorRuntime,
) -> ffi::Decimal {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let exchanges = cryptex::Exchanges::builder(cryptex::exchanges::Gemini::unauthenticated())
            .with(cryptex::exchanges::Binance::unauthenticated())
            .with(cryptex::exchanges::Coinbase::unauthenticated())
            .with(cryptex::exchanges::Kraken::unauthenticated())
            .with(cryptex::exchanges::KuCoin::unauthenticated())
            .with(cryptex::exchanges::Mexc::unauthenticated())
            .build();

        let rate = tor_runtime.runtime().block_on(async {
            tor_runtime
                .client()
                .get_latest_zec_to_usd_rate(&mut system_rng(), &exchanges)
                .await
        })?;

        ffi::Decimal::from_rust(rate)
            .ok_or_else(|| anyhow!("Exchange rate has too many significant figures: {}", rate))
    });
    unwrap_exc_or(
        res,
        ffi::Decimal::from_rust(rust_decimal::Decimal::NEGATIVE_ONE).expect("fits"),
    )
}

/// Fetches the current ZEC-USD exchange rate over Tor from the specified exchanges.
///
/// The result is a [`Decimal`] struct containing the fields necessary to construct an
/// [`NSDecimalNumber`](https://developer.apple.com/documentation/foundation/nsdecimalnumber/1416003-init).
///
/// Returns a negative value on error.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - `exchanges` must be non-null and valid for reads for
///   `exchanges_len * size_of::<ffi::ZecUsdExchange>()` bytes, and it must be properly
///   aligned. This means in particular:
///   - The entire memory range of this slice must be contained within a single allocated
///     object! Slices can never span across multiple allocated objects.
///   - `exchanges` must be non-null and aligned even for zero-length slices.
/// - `exchanges` must point to `exchanges_len` consecutive properly initialized values of
///   type `ffi::ZecUsdExchange`.
/// - The memory referenced by `exchanges` must not be mutated for the duration of the function
///   call.
/// - The total size `exchanges_len * size_of::<ffi::ZecUsdExchange>()` of the slice must
///   be no larger than `isize::MAX`, and adding that size to `exchanges` must not "wrap
///   around" the address space.  See the safety documentation of `pointer::offset`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_get_exchange_rate_usd_from(
    tor_runtime: *mut TorRuntime,
    trusted_exchange: ffi::ZecUsdExchange,
    exchanges: *const ffi::ZecUsdExchange,
    exchanges_len: usize,
) -> ffi::Decimal {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let exchanges = unsafe { slice::from_raw_parts(exchanges, exchanges_len) }
            .iter()
            .collect::<HashSet<_>>();
        if exchanges.contains(&trusted_exchange) {
            return Err(anyhow!(
                "Cannot use an exchange as both trusted and untrusted"
            ));
        }

        let exchanges = {
            let mut builder = match trusted_exchange {
                ffi::ZecUsdExchange::Binance => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Binance::unauthenticated())
                }
                ffi::ZecUsdExchange::CoinEx => {
                    cryptex::Exchanges::builder(cryptex::exchanges::CoinEx::unauthenticated())
                }
                ffi::ZecUsdExchange::Coinbase => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Coinbase::unauthenticated())
                }
                ffi::ZecUsdExchange::DigiFinex => {
                    cryptex::Exchanges::builder(cryptex::exchanges::DigiFinex::unauthenticated())
                }
                ffi::ZecUsdExchange::Gemini => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Gemini::unauthenticated())
                }
                ffi::ZecUsdExchange::Kraken => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Kraken::unauthenticated())
                }
                ffi::ZecUsdExchange::KuCoin => {
                    cryptex::Exchanges::builder(cryptex::exchanges::KuCoin::unauthenticated())
                }
                ffi::ZecUsdExchange::Mexc => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Mexc::unauthenticated())
                }
                ffi::ZecUsdExchange::Xt => {
                    cryptex::Exchanges::builder(cryptex::exchanges::Xt::unauthenticated())
                }
            };

            for exchange in exchanges {
                builder = match exchange {
                    ffi::ZecUsdExchange::Binance => {
                        builder.with(cryptex::exchanges::Binance::unauthenticated())
                    }
                    ffi::ZecUsdExchange::CoinEx => {
                        builder.with(cryptex::exchanges::CoinEx::unauthenticated())
                    }
                    ffi::ZecUsdExchange::Coinbase => {
                        builder.with(cryptex::exchanges::Coinbase::unauthenticated())
                    }
                    ffi::ZecUsdExchange::DigiFinex => {
                        builder.with(cryptex::exchanges::DigiFinex::unauthenticated())
                    }
                    ffi::ZecUsdExchange::Gemini => {
                        builder.with(cryptex::exchanges::Gemini::unauthenticated())
                    }
                    ffi::ZecUsdExchange::Kraken => {
                        builder.with(cryptex::exchanges::Kraken::unauthenticated())
                    }
                    ffi::ZecUsdExchange::KuCoin => {
                        builder.with(cryptex::exchanges::KuCoin::unauthenticated())
                    }
                    ffi::ZecUsdExchange::Mexc => {
                        builder.with(cryptex::exchanges::Mexc::unauthenticated())
                    }
                    ffi::ZecUsdExchange::Xt => {
                        builder.with(cryptex::exchanges::Xt::unauthenticated())
                    }
                };
            }
            builder.build()
        };

        let rate = tor_runtime.runtime().block_on(async {
            tor_runtime
                .client()
                .get_latest_zec_to_usd_rate(&mut system_rng(), &exchanges)
                .await
        })?;

        ffi::Decimal::from_rust(rate)
            .ok_or_else(|| anyhow!("Exchange rate has too many significant figures: {}", rate))
    });
    unwrap_exc_or(
        res,
        ffi::Decimal::from_rust(rust_decimal::Decimal::NEGATIVE_ONE).expect("fits"),
    )
}

/// Connects to the lightwalletd server at the given endpoint.
///
/// Each connection returned by this method is isolated from any other Tor usage.
///
/// # Safety
///
/// - `tor_runtime` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut TorRuntime` that has not previously been freed.
/// - `tor_runtime` must not be passed to two FFI calls at the same time.
/// - `endpoint` must be non-null and must point to a null-terminated UTF-8 string.
/// - Call [`zcashlc_free_tor_lwd_conn`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_connect_to_lightwalletd(
    tor_runtime: *mut TorRuntime,
    endpoint: *const c_char,
) -> *mut tor::LwdConn {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut TorRuntime` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `TorRuntime` whenever we get an error that is due to a panic.
    let tor_runtime = AssertUnwindSafe(tor_runtime);

    let res = catch_panic(|| {
        let tor_runtime =
            unsafe { tor_runtime.as_mut() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;

        let endpoint = unsafe { CStr::from_ptr(endpoint).to_str()? }
            .try_into()
            .map_err(|e| anyhow!("Invalid lightwalletd endpoint: {e}"))?;

        let lwd_conn = tor_runtime.connect_to_lightwalletd(endpoint)?;

        Ok(Box::into_raw(Box::new(lwd_conn)))
    });
    unwrap_exc_or_null(res)
}

/// Creates an isolated submission connection with one remaining monotonic budget in milliseconds.
/// Setup, latest-block reads, submission and transaction lookup share that deadline. The connection
/// owns the executor of its writer tasks: freeing it retires those tasks before returning.
/// Ordinary connections and streaming calls keep their existing timeout behavior.
///
/// # Safety
///
/// The pointer, string and exclusive-access requirements of
/// [`zcashlc_tor_connect_to_lightwalletd`] apply. Free the result with
/// [`zcashlc_free_tor_lwd_conn`]. A zero timeout fails without connecting.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_connect_to_lightwalletd_with_timeout(
    tor_runtime: *mut TorRuntime,
    endpoint: *const c_char,
    timeout_ms: u64,
) -> *mut tor::LwdConn {
    let tor_runtime = AssertUnwindSafe(tor_runtime);
    let result = catch_panic(|| {
        let runtime =
            unsafe { tor_runtime.as_ref() }.ok_or_else(|| anyhow!("A Tor runtime is required"))?;
        let endpoint = unsafe { CStr::from_ptr(endpoint).to_str()? }
            .try_into()
            .map_err(|error| anyhow!("Invalid lightwalletd endpoint: {error}"))?;
        let connection = runtime.connect_to_lightwalletd_with_timeout(endpoint, timeout_ms)?;
        Ok(Box::into_raw(Box::new(connection)))
    });
    unwrap_exc_or_null(result)
}

/// Frees a Tor lightwalletd connection.
///
/// # Safety
///
/// - If `ptr` is non-null, it must be a pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_free_tor_lwd_conn(ptr: *mut tor::LwdConn) {
    if !ptr.is_null() {
        let s: Box<tor::LwdConn> = unsafe { Box::from_raw(ptr) };
        drop(s);
    }
}

/// Returns information about this lightwalletd instance and the blockchain.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_get_info(
    lwd_conn: *mut tor::LwdConn,
) -> *mut ffi::BoxedSlice {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let info = lwd_conn.get_lightd_info()?;

        Ok(ffi::BoxedSlice::some(info.encode_to_vec()))
    });
    unwrap_exc_or_null(res)
}

/// Fetches the height and hash of the block at the tip of the best chain.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `height_ret` must be non-null and valid for writes for 4 bytes, and it must have an
///   alignment of `1`.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_latest_block(
    lwd_conn: *mut tor::LwdConn,
    height_ret: *mut u32,
) -> *mut ffi::BoxedSlice {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let height_ret = unsafe { height_ret.as_mut() }.ok_or_else(|| {
            anyhow!("A mutable pointer to a UInt32 is required to return the height")
        })?;

        let (height, hash) = lwd_conn.get_latest_block()?;

        *height_ret = height.into();

        Ok(ffi::BoxedSlice::some(hash.0.to_vec()))
    });
    unwrap_exc_or_null(res)
}

/// Fetches the transaction with the given ID.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `txid_bytes` must be non-null and valid for reads for 32 bytes, and it must have an
///   alignment of `1`.
/// - `height_ret` must be non-null and valid for writes for 8 bytes, and it must have an
///   alignment of `1`.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_fetch_transaction(
    lwd_conn: *mut tor::LwdConn,
    txid_bytes: *const u8,
    height_ret: *mut u64,
) -> *mut ffi::BoxedSlice {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let txid_bytes = unsafe { slice::from_raw_parts(txid_bytes, 32) };
        let txid = TxId::from_bytes(txid_bytes.try_into().unwrap());

        let height_ret = unsafe { height_ret.as_mut() }.ok_or_else(|| {
            anyhow!("A mutable pointer to a UInt64 is required to return the height")
        })?;

        let (tx, height) = lwd_conn.get_transaction(txid)?;

        *height_ret = height;

        Ok(ffi::BoxedSlice::some(tx))
    });
    unwrap_exc_or_null(res)
}

/// Submits a transaction to the Zcash network via the given lightwalletd connection.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `tx` must be non-null and valid for reads for `tx_len` bytes, and it must have an
///   alignment of `1`.
/// - The memory referenced by `tx` must not be mutated for the duration of the function call.
/// - The total size `tx_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_submit_transaction(
    lwd_conn: *mut tor::LwdConn,
    tx: *const u8,
    tx_len: usize,
) -> bool {
    // SAFETY: Callers would have to do the following for unwind safety (#194):
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let tx_bytes = unsafe { slice::from_raw_parts(tx, tx_len) };

        lwd_conn.send_transaction(tx_bytes.to_vec())?;

        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// Fetches the note commitment tree state corresponding to the given block height.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - Call [`zcashlc_free_boxed_slice`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_get_tree_state(
    lwd_conn: *mut tor::LwdConn,
    height: u32,
) -> *mut ffi::BoxedSlice {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let height = BlockHeight::from(height);

        let treestate = lwd_conn.get_tree_state(height)?;

        Ok(ffi::BoxedSlice::some(treestate.encode_to_vec()))
    });
    unwrap_exc_or_null(res)
}

/// Finds all transactions associated with the given transparent address within the given block
/// range, and calls [`decrypt_and_store_transaction`] with each such transaction.
///
/// The query to the light wallet server will cover the provided block range. The end height is
/// optional; to omit the end height for the query range use the sentinel value `-1`. If any other
/// value is specified, it must be in the range of a valid u32. Note that older versions of
/// `lightwalletd` will return an error if the end height is not specified.
///
/// Returns an [`ffi::AddressCheckResult`] if successful, or a null pointer in the case of an
/// error.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_address_check_result`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_update_transparent_address_transactions(
    lwd_conn: *mut tor::LwdConn,
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    address: *const c_char,
    start: u32,
    end: i64,
) -> *mut ffi::AddressCheckResult {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };

        let addr_str = unsafe { CStr::from_ptr(address).to_str()? };
        let addr = TransparentAddress::decode(&network, addr_str)?;

        let cur_height = db_data
            .chain_height()?
            .ok_or(SqliteClientError::ChainHeightUnknown)?;

        let mut found = None;
        lwd_conn.with_taddress_transactions(
            &network,
            addr,
            BlockHeight::from(start),
            parse_optional_height(end)?,
            |tx_data, mined_height| {
                found = Some(addr);
                let consensus_branch_id =
                    BranchId::for_height(&network, mined_height.unwrap_or(cur_height + 1));

                let tx = Transaction::read(&tx_data[..], consensus_branch_id)?;
                decrypt_and_store_transaction(&network, &mut db_data, &tx, mined_height)?;

                Ok(())
            },
        )?;

        Ok(ffi::AddressCheckResult::from_rust(&network, found))
    });

    unwrap_exc_or_null(res)
}

/// The `max_transactions` of [`zcashlc_tor_lwd_conn_fetch_pq_history`] that sets no count limit.
pub const PQ_HISTORY_NO_COUNT_LIMIT: u32 = 0;

/// Fetches a server's reply to a post-quantum history request over the Tor connection, read no
/// further than the caller reads such a reply.
///
/// Asks the server for the transactions involving the post-quantum receiver whose canonical lookup
/// address on the network is `lookup_address`, from `start_height` through `end_height`, both
/// included, as the SDK asks `GetTaddressTransactions` over plain gRPC. A legacy transparent
/// address is refused. The reply is read until its first transaction that passes one of the limits
/// the caller applies to such a reply, which it passes in: the transaction is one more than
/// `max_transactions` (no count limit applies when that is [`PQ_HISTORY_NO_COUNT_LIMIT`]), it is
/// longer than `max_transaction_bytes`, or it takes the bytes charged for the reply past
/// `byte_budget`, each transaction charged its length but no less than `min_transaction_bytes`.
/// That transaction is kept and the rest of the reply is not read, so that a caller that applies
/// the same limits to what this returns, as it applies them to a stream, meets that transaction and
/// decides on it. Nothing else is decided here: the transactions are returned in the order the
/// server sent them, each as the server sent it, with the height the server reports for it.
///
/// Returns null on error, with the last error set, which names no address: `lookup_address` is not
/// the lookup address of a post-quantum receiver on the network, `end_height` is below
/// `start_height`, `min_transaction_bytes` is zero, `lwd_conn` is null, the server fails the
/// request, or the deadline of a connection that has one passes before the reply is read.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `lookup_address` must be non-null and must point to a null-terminated string that is not
///   mutated for the duration of the function call.
/// - Call [`zcashlc_free_pq_history_raw_transactions`](ffi::zcashlc_free_pq_history_raw_transactions)
///   to free the memory associated with the returned pointer when done using it.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)] // the connection and network, the request, then the limits
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_fetch_pq_history(
    lwd_conn: *mut tor::LwdConn,
    network_id: u32,
    lookup_address: *const c_char,
    start_height: u32,
    end_height: u32,
    max_transactions: u32,
    byte_budget: u64,
    max_transaction_bytes: u64,
    min_transaction_bytes: u64,
) -> *mut ffi::PqHistoryRawTransactions {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        // A string that is not UTF-8 is not a lookup address either.
        let lookup_address = if lookup_address.is_null() {
            Err(tor_reply::RequestError::NotALookupAddress)
        } else {
            unsafe { CStr::from_ptr(lookup_address) }
                .to_str()
                .map_err(|_| tor_reply::RequestError::NotALookupAddress)
        }
        .map_err(tor_reply::FetchError::from)?;
        let request = tor_reply::HistoryRequest::new(
            &network,
            lookup_address,
            BlockHeight::from_u32(start_height),
            BlockHeight::from_u32(end_height),
        )
        .map_err(tor_reply::FetchError::from)?;
        let max_transactions = match max_transactions {
            PQ_HISTORY_NO_COUNT_LIMIT => None,
            limit => NonZeroU32::new(limit),
        };
        let limits = tor_reply::ReplyLimits::new(
            max_transactions,
            tor_reply::ByteCount::new(byte_budget),
            tor_reply::ByteCount::new(max_transaction_bytes),
            tor_reply::ByteCount::new(min_transaction_bytes),
        )
        .map_err(tor_reply::FetchError::from)?;
        let lwd_conn = unsafe { lwd_conn.as_mut() }.ok_or(tor_reply::FetchError::NoConnection)?;

        let reply = tor_reply::read_bounded(lwd_conn, &network, &request, limits)?;
        Ok(ffi::PqHistoryRawTransactions::ptr_from_vec(reply))
    });
    unwrap_exc_or_null(res)
}

/// Checks to find any UTXOs associated with the given transparent address.
///
/// This check will cover the block range starting at the exposure height for that address, if
/// known, or otherwise at the birthday height of the specified account.
///
/// Returns an [`ffi::AddressCheckResult`] if successful, or a null pointer in the case of an
/// error.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_address_check_result`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_fetch_utxos_by_address(
    lwd_conn: *mut tor::LwdConn,
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    address: *const c_char,
) -> *mut ffi::AddressCheckResult {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let addr_str = unsafe { CStr::from_ptr(address).to_str()? };
        let addr = TransparentAddress::decode(&network, addr_str)?;

        let mut found = None;
        if let Some(meta) = db_data
            .get_transparent_address_metadata(account_uuid, &TransparentReceiver::from(addr))?
        {
            lwd_conn.with_taddress_utxos(
                &network,
                addr,
                match meta.exposure() {
                    Exposure::Exposed { at_height, .. } => Some(at_height),
                    Exposure::Unknown | Exposure::CannotKnow => {
                        Some(db_data.get_account_birthday(account_uuid)?)
                    }
                },
                None,
                |output| {
                    found = Some(addr);
                    db_data.put_received_transparent_utxo(&output)?;
                    Ok(())
                },
            )?;
        }

        Ok(ffi::AddressCheckResult::from_rust(&network, found))
    });

    unwrap_exc_or_null(res)
}

/// How many blocks back the single-use transparent address check looks: the blocks within one day
/// of target time before `tip` (1,152 at 75 s, 3,456 at 25 s).
fn single_use_taddr_exposure_depth<P: Parameters>(params: &P, tip: BlockHeight) -> u32 {
    const ONE_DAY_SECONDS: i64 = 24 * 60 * 60;
    tip - block_spacing::height_after_target_seconds(params, tip, -ONE_DAY_SECONDS)
}

/// The delay before an address that received nothing is checked again: `offset_blocks` blocks at
/// the target spacing of the block after `tip`. It always fits a `u32`.
fn single_use_taddr_check_offset_seconds<P: Parameters>(
    params: &P,
    tip: BlockHeight,
    offset_blocks: f64,
) -> u32 {
    (offset_blocks * f64::from(block_spacing::pow_target_spacing(params, tip + 1))).round() as u32
}

/// Checks to find any single-use ephemeral addresses exposed in the past day that have not yet
/// received funds, excluding any whose next check time is in the future. This will then choose the
/// address that is most overdue for checking, retrieve any UTXOs for that address over Tor, and
/// add them to the wallet database. If no such UTXOs are found, the check will be rescheduled
/// following an expoential-backoff-with-jitter algorithm.
///
/// Returns an [`ffi::AddressCheckResult`] if successful, or a null pointer in the case of an
/// error.
///
/// # Safety
///
/// - `lwd_conn` must be a non-null pointer returned by a `zcashlc_*` method with
///   return type `*mut tor::LwdConn` that has not previously been freed.
/// - `lwd_conn` must not be passed to two FFI calls at the same time.
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - Call [`zcashlc_free_address_check_result`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_tor_lwd_conn_check_single_use_taddr(
    lwd_conn: *mut tor::LwdConn,
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::AddressCheckResult {
    // SAFETY: We ensure unwind safety by:
    // - using `*mut tor::LwdConn` and respecting mutability rules on the Swift side, to
    //   avoid observing the effects of a panic in another thread.
    // - discarding the `tor::LwdConn` whenever we get an error that is due to a panic.
    let lwd_conn = AssertUnwindSafe(lwd_conn);

    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let mut db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let lwd_conn = unsafe { lwd_conn.as_mut() }
            .ok_or_else(|| anyhow!("A Tor lightwalletd connection is required"))?;

        // The look-back is measured back from the chain tip, so the tip is read first.
        let cur_height = db_data
            .chain_height()?
            .ok_or(SqliteClientError::ChainHeightUnknown)?;
        let max_exposure_depth = single_use_taddr_exposure_depth(&network, cur_height);
        let addrs =
            db_data.get_ephemeral_transparent_receivers(account_uuid, max_exposure_depth, true)?;

        // pick the address with the minimum check time that is less than or equal to now (or
        // absent)
        let now = SystemTime::now();
        let selected_addr_meta = addrs
            .into_iter()
            .filter(|(_, meta)| {
                meta.next_check_time().iter().all(|t| t <= &now)
                    && matches!(meta.exposure(), Exposure::Exposed { .. })
            })
            .min_by_key(|(_, meta)| meta.next_check_time());

        let mut found = None;
        if let Some((addr, meta)) = selected_addr_meta {
            lwd_conn.with_taddress_transactions(
                &network,
                addr,
                match meta.exposure() {
                    Exposure::Exposed { at_height, .. } => at_height,
                    Exposure::Unknown | Exposure::CannotKnow => {
                        panic!("unexposed addresses should have already been filtered out");
                    }
                },
                Some(cur_height + 1),
                |tx_data, mined_height| {
                    found = Some(addr);
                    let consensus_branch_id =
                        BranchId::for_height(&network, mined_height.unwrap_or(cur_height + 1));

                    let tx = Transaction::read(&tx_data[..], consensus_branch_id)?;
                    decrypt_and_store_transaction(&network, &mut db_data, &tx, mined_height)?;

                    Ok(())
                },
            )?;

            if found.is_none() {
                let blocks_since_exposure = match meta.exposure() {
                    Exposure::Exposed { at_height, .. } => {
                        f64::from(std::cmp::max(cur_height - at_height, 1))
                    }
                    Exposure::Unknown => 1.0,
                    Exposure::CannotKnow => 1.0,
                };

                // We will schedule the next check to occur after approximately
                // log2(blocks_since_exposure) additional blocks.
                let offset_blocks = blocks_since_exposure.log2();
                let offset_seconds =
                    single_use_taddr_check_offset_seconds(&network, cur_height, offset_blocks);
                db_data.schedule_next_check(&TransparentReceiver::from(addr), offset_seconds)?;
            }
        }

        Ok(ffi::AddressCheckResult::from_rust(&network, found))
    });

    unwrap_exc_or_null(res)
}

/// Selects the single-use transparent address most overdue for a check: exposed in the past day,
/// not yet funded, with no check scheduled in the future. The caller fetches its transactions over
/// its own transport, stores them with [`zcashlc_decrypt_and_store_transaction`] and, when there
/// were none, calls [`zcashlc_schedule_single_use_taddr_check`]. This is the wallet half of
/// [`zcashlc_tor_lwd_conn_check_single_use_taddr`].
///
/// Returns a [`ffi::TransparentAddressCheck`] if successful, or a null pointer in the case of an
/// error.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - Call [`ffi::zcashlc_free_transparent_address_check`] to free the memory associated with the
///   returned pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_single_use_taddr_to_check(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
) -> *mut ffi::TransparentAddressCheck {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        // The look-back is measured from the chain tip across target-spacing changes.
        let cur_height = db_data
            .chain_height()?
            .ok_or(SqliteClientError::ChainHeightUnknown)?;
        let max_exposure_depth = single_use_taddr_exposure_depth(&network, cur_height);
        let addrs =
            db_data.get_ephemeral_transparent_receivers(account_uuid, max_exposure_depth, true)?;

        // pick the address with the minimum check time that is less than or equal to now (or
        // absent)
        let now = SystemTime::now();
        let selected_addr_meta = addrs
            .into_iter()
            .filter(|(_, meta)| {
                meta.next_check_time().iter().all(|t| t <= &now)
                    && matches!(meta.exposure(), Exposure::Exposed { .. })
            })
            .min_by_key(|(_, meta)| meta.next_check_time());

        let Some((addr, meta)) = selected_addr_meta else {
            return Ok(ffi::TransparentAddressCheck::from_rust(&network, None));
        };
        let start = match meta.exposure() {
            Exposure::Exposed { at_height, .. } => at_height,
            Exposure::Unknown | Exposure::CannotKnow => {
                panic!("unexposed addresses should have already been filtered out");
            }
        };

        Ok(ffi::TransparentAddressCheck::from_rust(
            &network,
            Some((addr, u32::from(start), u32::from(cur_height + 1))),
        ))
    });

    unwrap_exc_or_null(res)
}

/// Schedules the next check of a single-use transparent address whose check found nothing, after
/// approximately log2(blocks since exposure) additional blocks (exponential back-off).
///
/// Returns `true` on success, `false` on error.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - `address` must be non-null and must point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_schedule_single_use_taddr_check(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    address: *const c_char,
) -> bool {
    let res = catch_panic(|| unsafe {
        schedule_single_use_taddr_check_with_rng(
            system_rng(),
            db_data,
            db_data_len,
            network_id,
            account_uuid_bytes,
            address,
        )
    });
    unwrap_exc_or(res, false)
}

/// The OHTTP wallet scheduling operation, with randomness supplied at the FFI boundary.
///
/// # Safety
///
/// The pointer arguments follow `zcashlc_schedule_single_use_taddr_check`'s contract.
unsafe fn schedule_single_use_taddr_check_with_rng(
    rng: impl rand::CryptoRng,
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    address: *const c_char,
) -> anyhow::Result<bool> {
    let network = parse_network(network_id)?;
    let mut db_data = unsafe { wallet_db(rng, db_data, db_data_len, network)? };
    let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

    let addr_str = unsafe { CStr::from_ptr(address).to_str()? };
    let addr = TransparentAddress::decode(&network, addr_str)?;

    let cur_height = db_data
        .chain_height()?
        .ok_or(SqliteClientError::ChainHeightUnknown)?;
    let meta = db_data
        .get_transparent_address_metadata(account_uuid, &TransparentReceiver::from(addr))?
        .ok_or_else(|| anyhow!("{addr_str} is not an address of the account"))?;

    let blocks_since_exposure = match meta.exposure() {
        Exposure::Exposed { at_height, .. } => f64::from(std::cmp::max(cur_height - at_height, 1)),
        Exposure::Unknown => 1.0,
        Exposure::CannotKnow => 1.0,
    };

    // We will schedule the next check to occur after approximately
    // log2(blocks_since_exposure) additional blocks.
    let offset_blocks = blocks_since_exposure.log2();
    let offset_seconds = single_use_taddr_check_offset_seconds(&network, cur_height, offset_blocks);
    db_data.schedule_next_check(&TransparentReceiver::from(addr), offset_seconds)?;

    Ok(true)
}

/// The height from which UTXOs of `address` are looked for: its exposure height when known, else
/// the birthday of the account. This is the wallet half of [`zcashlc_tor_lwd_conn_fetch_utxos_by_address`];
/// the UTXOs found are stored with [`zcashlc_put_utxo`].
///
/// Returns the height, `-1` when `address` is not one of the account's, or `-2` in the case of an
/// error.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, and it must have an
///   alignment of `1`. Its contents must be a string representing a valid system path in the
///   operating system's preferred representation.
/// - The memory referenced by `db_data` must not be mutated for the duration of the function call.
/// - The total size `db_data_len` must be no larger than `isize::MAX`. See the safety
///   documentation of pointer::offset.
/// - `account_uuid_bytes` must be non-null and valid for reads for 16 bytes, and it must have an
///   alignment of `1`.
/// - `address` must be non-null and must point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_transparent_address_utxo_start_height(
    db_data: *const u8,
    db_data_len: usize,
    network_id: u32,
    account_uuid_bytes: *const u8,
    address: *const c_char,
) -> i64 {
    let res = catch_panic(|| {
        let network = parse_network(network_id)?;
        let db_data = unsafe { wallet_db(system_rng(), db_data, db_data_len, network)? };
        let account_uuid = account_uuid_from_bytes(account_uuid_bytes)?;

        let addr_str = unsafe { CStr::from_ptr(address).to_str()? };
        let addr = TransparentAddress::decode(&network, addr_str)?;

        let Some(meta) = db_data
            .get_transparent_address_metadata(account_uuid, &TransparentReceiver::from(addr))?
        else {
            return Ok(-1);
        };
        let start = match meta.exposure() {
            Exposure::Exposed { at_height, .. } => at_height,
            Exposure::Unknown | Exposure::CannotKnow => {
                db_data.get_account_birthday(account_uuid)?
            }
        };

        Ok(i64::from(u32::from(start)))
    });

    unwrap_exc_or(res, -2)
}

//
// Utility functions
//

/// `network_id` value for Testnet, accepted by [`parse_network`] and every
/// `zcashlc_*` FFI that takes a `network_id` parameter.
pub(crate) const NETWORK_ID_TESTNET: u32 = 0;

/// `network_id` value for Mainnet, accepted by [`parse_network`] and every
/// `zcashlc_*` FFI that takes a `network_id` parameter.
pub(crate) const NETWORK_ID_MAINNET: u32 = 1;

/// `network_id` value for a custom-parameter network. Its base identity + per-NU activation heights must
/// be registered once via [`zcashlc_set_custom_network`] before any `zcashlc_*` call uses it.
pub(crate) const NETWORK_ID_REGTEST: u32 = 2;

/// Consensus parameters passed across the FFI: either a standard [`Network`] (Mainnet/Testnet, with
/// activation heights baked into librustzcash) or a **custom network** — a chosen base identity
/// (`base`, which determines address encoding and `chainName`) combined with per-NU activation heights
/// ([`LocalNetwork`]) configured at runtime. This is how the SDK connects to a custom-parameter node
/// (e.g. a modified-mainnet Ironwood backend: `base = Main`, NU6.3 at a custom height). Implements
/// [`Parameters`] purely by delegation, so it is a drop-in replacement for the concrete `Network`
/// everywhere the FFI threads network parameters.
#[derive(Clone, Copy)]
pub(crate) enum NetworkParams {
    Standard(Network),
    Custom {
        base: NetworkType,
        local: LocalNetwork,
    },
}

impl Parameters for NetworkParams {
    fn network_type(&self) -> NetworkType {
        match self {
            NetworkParams::Standard(network) => network.network_type(),
            // Identity (address HRPs, chainName) comes from the chosen base network, not from
            // `LocalNetwork` (whose `network_type()` is always Regtest).
            NetworkParams::Custom { base, .. } => *base,
        }
    }

    fn activation_height(&self, nu: NetworkUpgrade) -> Option<BlockHeight> {
        match self {
            NetworkParams::Standard(network) => network.activation_height(nu),
            NetworkParams::Custom { local, .. } => local.activation_height(nu),
        }
    }
}

/// The custom network's base identity + per-NU activation heights, configured once via
/// [`zcashlc_set_custom_network`] and read back by [`parse_network`] for `network_id`
/// [`NETWORK_ID_REGTEST`]. `None` until set.
static CUSTOM_PARAMS: std::sync::RwLock<Option<(NetworkType, LocalNetwork)>> =
    std::sync::RwLock::new(None);

/// Serializes the tests that write [`CUSTOM_PARAMS`].
///
/// The slot is process-global and the harness runs tests in parallel threads of
/// a single process, so a test that registers a custom network is visible to
/// every other test in the binary — including the ones that assert the slot is
/// unset, or that a *different* network is registered. Every test that touches
/// it holds [`CustomNetworkGuard`] for its whole body instead.
#[cfg(test)]
static CUSTOM_PARAMS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Exclusive use of the process-global custom-network slot for one test, with
/// whatever was registered before put back when the test ends.
///
/// There is no FFI way to clear the slot — [`zcashlc_set_custom_network`] only
/// ever writes a registration — so restoring is this guard's job.
#[cfg(test)]
pub(crate) struct CustomNetworkGuard {
    /// Held for the guard's lifetime; dropped after [`Drop::drop`] restores.
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: Option<(NetworkType, LocalNetwork)>,
}

#[cfg(test)]
impl Drop for CustomNetworkGuard {
    fn drop(&mut self) {
        // A test that panicked while holding a lock poisons it, and the slot
        // still has to go back: otherwise every test that runs afterwards
        // inherits the network of whichever test failed.
        let mut slot = CUSTOM_PARAMS.write().unwrap_or_else(|e| e.into_inner());
        *slot = self.previous;
    }
}

/// Take the custom-network slot for the duration of the calling test.
#[cfg(test)]
pub(crate) fn lock_custom_network() -> CustomNetworkGuard {
    let lock = CUSTOM_PARAMS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let previous = *CUSTOM_PARAMS.read().unwrap_or_else(|e| e.into_inner());
    CustomNetworkGuard {
        _lock: lock,
        previous,
    }
}

/// Maps an FFI `network_id` to its [`NetworkType`], used to select the base identity of a custom network.
fn network_type_for_id(network_id: u32) -> Option<NetworkType> {
    match network_id {
        NETWORK_ID_TESTNET => Some(NetworkType::Test),
        NETWORK_ID_MAINNET => Some(NetworkType::Main),
        NETWORK_ID_REGTEST => Some(NetworkType::Regtest),
        _ => None,
    }
}

/// Result of [`zcashlc_set_custom_network`]: the custom network is registered, either fresh or
/// identical to the registration already in place.
pub const CUSTOM_NETWORK_REGISTERED: i32 = 0;

/// Result of [`zcashlc_set_custom_network`]: the custom network is registered and replaced a
/// different registration, which is a host configuration bug.
pub const CUSTOM_NETWORK_REPLACED: i32 = 1;

/// Result of [`zcashlc_set_custom_network`]: the custom network is refused and nothing is
/// registered. The heights go backwards (an upgrade's height is below the height of an earlier
/// upgrade), the base network is invalid, or the lock is poisoned.
pub const CUSTOM_NETWORK_REFUSED: i32 = -1;

/// Registers the **custom network** resolved for `network_id` [`NETWORK_ID_REGTEST`], which every
/// subsequent `zcashlc_*` call resolves through [`parse_network`]. `base_network_id` selects the base
/// identity — address encoding and `chainName` — as mainnet (1), testnet (0), or regtest (2); the
/// activation heights are custom regardless. Each height argument is a block height, or a negative
/// value for an upgrade without a height of its own; set them to mirror the `nuparams` of the node /
/// `lightwalletd` being connected to. Network upgrades activate in order: an upgrade without a height
/// activates together with the next upgrade that has one, and an upgrade after the last one with a
/// height does not activate on this network. Idempotent; intended to be called once at init.
///
/// Returns [`CUSTOM_NETWORK_REGISTERED`] on a fresh registration or an identical re-registration,
/// [`CUSTOM_NETWORK_REPLACED`] when the call replaced a different existing configuration, and
/// [`CUSTOM_NETWORK_REFUSED`], registering nothing, on an invalid `base_network_id`, on heights that
/// go backwards (an upgrade's height below the height of an earlier upgrade) or on a poisoned lock.
/// A replacement is still applied (last writer wins, since per-instance state such as checkpoint
/// sources follows the newest `Initializer`), but the caller should treat a conflicting
/// re-registration as a host configuration bug: the parameters are process-global, so two live
/// instances with different custom networks cannot both be honored.
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_set_custom_network(
    base_network_id: u32,
    overwinter: i64,
    sapling: i64,
    blossom: i64,
    heartwood: i64,
    canopy: i64,
    nu5: i64,
    nu6: i64,
    nu6_1: i64,
    nu6_2: i64,
    nu6_3: i64,
    nu7: i64,
    nu8: i64,
) -> i32 {
    fn height(value: i64) -> Option<BlockHeight> {
        u32::try_from(value).ok().map(BlockHeight::from_u32)
    }

    let Some(base) = network_type_for_id(base_network_id) else {
        return CUSTOM_NETWORK_REFUSED;
    };
    let heights = [
        (NetworkUpgrade::Overwinter, height(overwinter)),
        (NetworkUpgrade::Sapling, height(sapling)),
        (NetworkUpgrade::Blossom, height(blossom)),
        (NetworkUpgrade::Heartwood, height(heartwood)),
        (NetworkUpgrade::Canopy, height(canopy)),
        (NetworkUpgrade::Nu5, height(nu5)),
        (NetworkUpgrade::Nu6, height(nu6)),
        (NetworkUpgrade::Nu6_1, height(nu6_1)),
        (NetworkUpgrade::Nu6_2, height(nu6_2)),
        (NetworkUpgrade::Nu6_3, height(nu6_3)),
        (NetworkUpgrade::Nu7, height(nu7)),
        (NetworkUpgrade::Nu8, height(nu8)),
    ];

    let Ok(local) = custom_network::local_network_from_heights(&heights) else {
        return CUSTOM_NETWORK_REFUSED;
    };

    match CUSTOM_PARAMS.write() {
        Ok(mut guard) => {
            let replaced_different = matches!(*guard, Some(existing) if existing != (base, local));
            *guard = Some((base, local));
            if replaced_different {
                CUSTOM_NETWORK_REPLACED
            } else {
                CUSTOM_NETWORK_REGISTERED
            }
        }
        Err(_) => CUSTOM_NETWORK_REFUSED,
    }
}

/// Decodes the `ovk_policy` argument of `zcashlc_create_proposed_transactions`.
fn parse_ovk_policy(value: u32) -> anyhow::Result<OvkPolicy> {
    match value {
        0 => Ok(OvkPolicy::Sender),
        1 => Ok(OvkPolicy::Discard),
        _ => Err(anyhow!("Invalid OVK policy: {value}")),
    }
}

pub(crate) fn parse_network(value: u32) -> anyhow::Result<NetworkParams> {
    match value {
        NETWORK_ID_TESTNET => Ok(NetworkParams::Standard(TestNetwork)),
        NETWORK_ID_MAINNET => Ok(NetworkParams::Standard(MainNetwork)),
        NETWORK_ID_REGTEST => {
            let guard = CUSTOM_PARAMS
                .read()
                .map_err(|_| anyhow!("custom network params lock is poisoned"))?;
            // `Option<(NetworkType, LocalNetwork)>` is `Copy`, so deref-copy out of the read guard.
            let (base, local) = (*guard).ok_or_else(|| {
                anyhow!(
                    "custom network (id {}) used before it was configured; call \
                     zcashlc_set_custom_network first",
                    NETWORK_ID_REGTEST,
                )
            })?;
            Ok(NetworkParams::Custom { base, local })
        }
        _ => Err(anyhow!(
            "Invalid network type: {}. Expected {}, {}, or {} for Testnet, Mainnet, or a custom network, respectively.",
            value,
            NETWORK_ID_TESTNET,
            NETWORK_ID_MAINNET,
            NETWORK_ID_REGTEST,
        )),
    }
}

/// Converts the given vector into a raw pointer and length.
///
/// # Safety
///
/// The memory associated with the returned pointer must be freed with an appropriate
/// method ([`free_ptr_from_vec`] or [`free_ptr_from_vec_with`]).
fn ptr_from_vec<T>(v: Vec<T>) -> (*mut T, usize) {
    // Going from Vec<_> to Box<[_]> drops the (extra) `capacity`, subject to memory
    // fitting <https://doc.rust-lang.org/nightly/std/alloc/trait.Allocator.html#memory-fitting>.
    // However, the guarantee for this was reverted in 1.77.0; we need to keep an eye on
    // <https://github.com/rust-lang/rust/issues/125941>.
    let boxed_slice: Box<[T]> = v.into_boxed_slice();
    let len = boxed_slice.len();
    let fat_ptr: *mut [T] = Box::into_raw(boxed_slice);
    // It is guaranteed to be possible to obtain a raw pointer to the start
    // of a slice by casting the pointer-to-slice, as documented e.g. at
    // <https://doc.rust-lang.org/std/primitive.pointer.html#method.as_mut_ptr>.
    // TODO: replace with `as_mut_ptr()` when that is stable.
    let slim_ptr: *mut T = fat_ptr as _;
    (slim_ptr, len)
}

/// Frees vectors that had been converted into raw pointers.
///
/// # Safety
///
/// - `ptr` and `len` must have been returned from the same call to `ptr_from_vec`.
fn free_ptr_from_vec<T>(ptr: *mut T, len: usize) {
    free_ptr_from_vec_with(ptr, len, |_| ());
}

/// Frees vectors that had been converted into raw pointers, the elements of which
/// themselves contain raw pointers that need freeing.
///
/// # Safety
///
/// - `ptr` and `len` must have been returned from the same call to `ptr_from_vec`.
fn free_ptr_from_vec_with<T>(ptr: *mut T, len: usize, f: impl Fn(&mut T)) {
    if !ptr.is_null() {
        let mut s = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) };
        for k in s.iter_mut() {
            f(k);
        }
        drop(s);
    }
}

pub(crate) fn parse_optional_height(value: i64) -> anyhow::Result<Option<BlockHeight>> {
    Ok(match value {
        -1 => None,
        _ => Some(BlockHeight::try_from(value)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;
    use zcash_address::unified::{self, Container as _, Encoding as _};
    use zcash_client_backend::data_api::chain;

    /// Swift rewinds the scan on a continuity failure and surfaces every other scan failure, so
    /// the prefix that tells them apart must follow upstream's own classification exactly. A
    /// wallet error is never a continuity failure, whatever its text says.
    #[test]
    fn only_continuity_scan_errors_carry_the_continuity_prefix() {
        use incrementalmerkletree::{Address, Level};
        use zcash_client_backend::scanning::ScanError;

        let at_height = BlockHeight::from_u32(20);
        let scan_errors = vec![
            ScanError::PrevHashMismatch { at_height },
            ScanError::BlockHashMismatch {
                at_height,
                stored: BlockHash([1; 32]),
                scanned: BlockHash([2; 32]),
            },
            ScanError::CommitmentTreeConflict {
                pool: ShieldedPool::Orchard,
                at_height,
                address: Address::from_parts(Level::from(3), 0),
            },
            ScanError::BlockHeightDiscontinuity {
                prev_height: at_height,
                new_height: BlockHeight::from_u32(22),
            },
            ScanError::TreeSizeMismatch {
                protocol: ShieldedPool::Sapling,
                at_height,
                given: 5,
                computed: 6,
            },
            ScanError::TreeSizeUnknown {
                protocol: ShieldedPool::Orchard,
                at_height,
            },
            ScanError::TreeSizeInvalid {
                protocol: ShieldedPool::Orchard,
                at_height,
            },
            ScanError::TreeSizeOverflow {
                protocol: ShieldedPool::Sapling,
                at_height,
            },
            ScanError::EncodingInvalid {
                at_height,
                txid: TxId::from_bytes([0; 32]),
                pool_type: ShieldedPool::Sapling,
                index: 0,
            },
            // The manifest always enables `transparent-inputs` on `zcash_client_backend`, which is
            // what defines this variant, so it needs no cfg here.
            ScanError::TransparentPrevoutInvalid {
                at_height,
                txid: TxId::from_bytes([0; 32]),
                index: 0,
            },
        ];

        let mut continuity_count = 0;
        for scan_error in scan_errors {
            let is_continuity = scan_error.is_continuity_error();
            continuity_count += usize::from(is_continuity);
            let error = scan_blocks_error(chain::error::Error::<String, String>::Scan(scan_error));
            let message = error.to_string();
            assert_eq!(
                message.starts_with("SCAN_CONTINUITY: "),
                is_continuity,
                "unexpected classification of {message}",
            );
            assert!(message.contains("Error while scanning blocks: "));
        }
        assert_eq!(continuity_count, 5);

        let wallet = scan_blocks_error(chain::error::Error::<String, String>::Wallet(
            "The parent hash of proposed block does not correspond".to_string(),
        ));
        assert!(!wallet.to_string().starts_with(SCAN_CONTINUITY_PREFIX));
        let source = scan_blocks_error(chain::error::Error::<String, String>::BlockSource(
            "missing block".to_string(),
        ));
        assert!(!source.to_string().starts_with(SCAN_CONTINUITY_PREFIX));
    }

    /// The C callers select the outgoing viewing key policy by number; only the two documented
    /// values are accepted, so a caller asking for an unrecoverable send is never silently given
    /// a recoverable one.
    #[test]
    fn ovk_policy_codes() {
        assert!(matches!(parse_ovk_policy(0).unwrap(), OvkPolicy::Sender));
        assert!(matches!(parse_ovk_policy(1).unwrap(), OvkPolicy::Discard));
        assert!(parse_ovk_policy(2).is_err());
        assert!(parse_ovk_policy(u32::MAX).is_err());
    }

    /// Every FFI function that takes a unified spending key decodes it with `decode_usk`, and each
    /// assumes the key holds all three spending keys, as every key the Swift layer derives does.
    /// The key type itself now also encodes a key for any non-empty subset of the protocols, so a
    /// key without one of them must still be refused when it is decoded.
    #[test]
    fn decode_usk_refuses_a_key_without_every_component() {
        let full = UnifiedSpendingKey::from_seed(&MainNetwork, &[7u8; 32], zip32::AccountId::ZERO)
            .expect("a spending key derives");
        let decode = |usk: &UnifiedSpendingKey| {
            let bytes = usk.to_bytes(Era::Orchard);
            let bytes = bytes.expose_secret();
            unsafe { decode_usk(bytes.as_ptr(), bytes.len()) }
        };

        assert!(decode(&full).is_ok());

        let partial = [
            UnifiedSpendingKey::from_parts(None, full.sapling().cloned(), full.orchard().cloned()),
            UnifiedSpendingKey::from_parts(
                full.transparent().cloned(),
                None,
                full.orchard().cloned(),
            ),
            UnifiedSpendingKey::from_parts(
                full.transparent().cloned(),
                full.sapling().cloned(),
                None,
            ),
        ];
        for (missing, usk) in ["transparent", "Sapling", "Orchard"]
            .into_iter()
            .zip(partial)
        {
            let usk = usk.expect("a partial key builds");
            let err = decode(&usk).expect_err("a key without every component is refused");
            assert!(
                err.to_string().contains(missing),
                "the error names the missing {missing} key: {err}"
            );
        }
    }

    /// The Swift layer stops on a priority code it does not know, so every priority, including
    /// `Anchor`, must reach it as one of the seven codes it has always had. `Anchor` ranges lie in
    /// the chain-tip window, so they take the `ChainTip` code.
    #[test]
    fn scan_priorities_keep_the_codes_the_swift_layer_knows() {
        let codes = [
            (ScanPriority::Ignored, 0),
            (ScanPriority::Scanned, 10),
            (ScanPriority::Historic, 20),
            (ScanPriority::OpenAdjacent, 30),
            (ScanPriority::FoundNote, 40),
            (ScanPriority::ChainTip, 50),
            (ScanPriority::Anchor, 50),
            (ScanPriority::Verify, 60),
        ];
        for (priority, code) in codes {
            assert_eq!(scan_priority_code(priority), code, "{priority:?}");
        }
    }

    /// Only the production network gets the ZIP 318 grid, whose anonymity set depends on every
    /// wallet sharing it. Testnet gets the shortened grid, so a migration passes through anchor
    /// boundaries fast enough to be exercised.
    #[test]
    fn only_mainnet_retains_anchors_on_the_zip_318_grid() {
        assert_eq!(
            anchor_retention_interval(NetworkParams::Standard(MainNetwork)),
            AnchorRetentionInterval::ZIP_318,
        );
        assert_eq!(
            anchor_retention_interval(NetworkParams::Standard(TestNetwork)),
            TEST_ANCHOR_RETENTION_INTERVAL,
        );
        assert_eq!(TEST_ANCHOR_RETENTION_INTERVAL.block_count().get(), 12);
    }

    /// Heights that go backwards (NU6 below NU5) are refused: nothing is registered, and a
    /// following resolve still sees the previous registration.
    #[test]
    fn a_custom_network_with_backwards_heights_is_refused_and_registers_nothing() {
        let _custom_network = lock_custom_network();

        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                100,
                50,
                -1,
                -1,
                -1,
                -1,
                -1
            ),
            CUSTOM_NETWORK_REFUSED
        );
        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                7,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1
            ),
            CUSTOM_NETWORK_REGISTERED
        );
        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                100,
                50,
                -1,
                -1,
                -1,
                -1,
                -1
            ),
            CUSTOM_NETWORK_REFUSED
        );
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(
            params.activation_height(NetworkUpgrade::Nu5),
            Some(BlockHeight::from_u32(7))
        );
    }

    /// A refusal on a fresh slot leaves it unregistered.
    #[test]
    fn a_refused_custom_network_leaves_the_slot_unregistered() {
        let _custom_network = lock_custom_network();
        *CUSTOM_PARAMS.write().unwrap() = None;

        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                100,
                50,
                -1,
                -1,
                -1,
                -1,
                -1
            ),
            CUSTOM_NETWORK_REFUSED
        );
        assert!(parse_network(NETWORK_ID_REGTEST).is_err());
    }

    /// An unknown base network is refused.
    #[test]
    fn a_custom_network_with_an_invalid_base_network_is_refused() {
        let _custom_network = lock_custom_network();

        assert_eq!(
            zcashlc_set_custom_network(99, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1),
            CUSTOM_NETWORK_REFUSED
        );
    }

    /// The default heights register, the same registration again is `REGISTERED`, and a different
    /// one replaces it and says so.
    #[test]
    fn a_custom_network_reports_registered_and_replaced() {
        let _custom_network = lock_custom_network();
        *CUSTOM_PARAMS.write().unwrap() = None;

        let register = |nu5: i64| {
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                nu5,
                -1,
                -1,
                -1,
                -1,
                -1,
                -1,
            )
        };
        assert_eq!(register(1), CUSTOM_NETWORK_REGISTERED);
        assert_eq!(register(1), CUSTOM_NETWORK_REGISTERED);
        assert_eq!(register(2), CUSTOM_NETWORK_REPLACED);
        assert_eq!(register(2), CUSTOM_NETWORK_REGISTERED);
    }

    /// The NU7 height a host passes to `zcashlc_set_custom_network` selects the NU7 branch from
    /// that height, and a negative height leaves NU7 not activated.
    #[test]
    fn the_custom_network_takes_its_nu7_height_from_the_ffi() {
        let _custom_network = lock_custom_network();

        assert_eq!(
            zcashlc_set_custom_network(NETWORK_ID_REGTEST, 1, 1, 1, 1, 1, 1, 1, 1, 1, 100, 300, -1,),
            CUSTOM_NETWORK_REGISTERED
        );
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(
            params.activation_height(NetworkUpgrade::Nu7),
            Some(BlockHeight::from_u32(300))
        );
        assert_eq!(
            BranchId::for_height(&params, BlockHeight::from_u32(299)),
            BranchId::Nu6_3
        );
        assert_eq!(
            BranchId::for_height(&params, BlockHeight::from_u32(300)),
            BranchId::Nu7
        );

        zcashlc_set_custom_network(NETWORK_ID_REGTEST, 1, 1, 1, 1, 1, 1, 1, 1, 1, 100, -1, -1);
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(params.activation_height(NetworkUpgrade::Nu7), None);
    }

    /// The NU8 height a host passes to `zcashlc_set_custom_network` selects the NU8 branch from
    /// that height, a negative height leaves NU8 not activated, and the built-in networks keep
    /// librustzcash's NU8 heights: 3,685,000 on mainnet and 4,726,000 on testnet.
    #[test]
    fn the_custom_network_takes_its_nu8_height_from_the_ffi() {
        let _custom_network = lock_custom_network();

        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_REGTEST,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                100,
                -1,
                1_000,
            ),
            CUSTOM_NETWORK_REGISTERED
        );
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(
            params.activation_height(NetworkUpgrade::Nu8),
            Some(BlockHeight::from_u32(1_000))
        );
        assert_eq!(
            BranchId::for_height(&params, BlockHeight::from_u32(999)),
            BranchId::Nu6_3
        );
        assert_eq!(
            BranchId::for_height(&params, BlockHeight::from_u32(1_000)),
            BranchId::Nu8
        );

        zcashlc_set_custom_network(NETWORK_ID_REGTEST, 1, 1, 1, 1, 1, 1, 1, 1, 1, 100, -1, -1);
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(params.activation_height(NetworkUpgrade::Nu8), None);

        // The built-in networks keep the heights librustzcash sets for them, whatever a custom
        // network was given.
        assert_eq!(
            MainNetwork.activation_height(NetworkUpgrade::Nu8),
            Some(BlockHeight::from_u32(3_685_000))
        );
        assert_eq!(
            TestNetwork.activation_height(NetworkUpgrade::Nu8),
            Some(BlockHeight::from_u32(4_726_000))
        );
    }

    /// A custom network registered with no NU8 height, as every caller from before the `nu8`
    /// argument passes it, never activates NU8: its branch stays NU7's however far past NU7 the
    /// chain goes.
    #[test]
    fn a_custom_network_without_an_nu8_height_never_activates_nu8() {
        let _custom_network = lock_custom_network();

        assert_eq!(
            zcashlc_set_custom_network(NETWORK_ID_REGTEST, 1, 1, 1, 1, 1, 1, 1, 1, 1, 100, 300, -1),
            CUSTOM_NETWORK_REGISTERED
        );
        let params = parse_network(NETWORK_ID_REGTEST).unwrap();
        assert_eq!(params.activation_height(NetworkUpgrade::Nu8), None);
        assert_eq!(
            BranchId::for_height(&params, BlockHeight::from_u32(10_000_000)),
            BranchId::Nu7
        );
    }

    /// A custom-parameter network is a test deployment even when it borrows mainnet's address
    /// encoding, so it must not inherit the production grid along with that identity.
    #[test]
    fn a_mainnet_based_custom_network_is_not_the_production_network() {
        let custom = NetworkParams::Custom {
            base: NetworkType::Main,
            local: LocalNetwork::new(&[(NetworkUpgrade::Nu7, BlockHeight::from_u32(1))])
                .expect("one step activates every upgrade through NU7"),
        };
        assert_eq!(
            anchor_retention_interval(custom),
            TEST_ANCHOR_RETENTION_INTERVAL,
        );
    }

    /// [MOB-1852] `update_chain_tip` re-queues the blocks up to the new tip as unscanned, and until
    /// they are scanned the wallet database reports every non-stabilized note as unspendable. A
    /// refresh alone therefore proves the tip moved, not that the spendable value can be trusted:
    /// freshness has to wait for the ChainTip-priority range to complete (`spendable_hint == 1`).
    #[test]
    fn a_refreshed_tip_is_not_fresh_until_its_chain_tip_range_is_scanned() {
        assert!(
            !fresh_tip_decision(false, true, 1, 0),
            "refreshed but not yet scanned to: the mask must stay on"
        );
        assert!(
            fresh_tip_decision(false, true, 1, 1),
            "refreshed and the chain-tip range completed: fresh"
        );
    }

    /// [MOB-1852] The rest of the rule is unchanged: the latch holds for the run, a pass that
    /// reached Done proves the tip, and nothing else does.
    #[test]
    fn tip_freshness_keeps_its_latch_and_its_done_rule() {
        assert!(
            fresh_tip_decision(true, false, 1, 0),
            "a latched fresh tip stays fresh within the run"
        );
        assert!(
            fresh_tip_decision(false, false, 3, 0),
            "a pass that reached Done proves the tip"
        );
        assert!(
            !fresh_tip_decision(false, false, 1, 0),
            "no refresh and not Done: not fresh"
        );
        assert!(
            !fresh_tip_decision(false, false, 1, 1),
            "a completed range without a refresh this run proves nothing"
        );
    }

    // ── The stop report ──────────────────────────────────────────────────────────────────────

    /// [MOB-2184] The C stop report carries the engine's whole report: each verdict as 1 or 0, each
    /// wait in whole milliseconds, and a wait too long to count in a `u64` of milliseconds as
    /// `u64::MAX`.
    #[test]
    fn the_c_stop_report_carries_both_verdicts_and_both_waits() {
        let report = slipstream_core::ffi_handle::StopReport {
            settled: true,
            drained: false,
            settle_wait: std::time::Duration::from_micros(1_500_999),
            drain_wait: std::time::Duration::MAX,
        };
        assert_eq!(
            FfiSlipstreamStopReport::from(report),
            FfiSlipstreamStopReport {
                settled: 1,
                drained: 0,
                settle_ms: 1_500,
                drain_ms: u64::MAX,
            }
        );
    }

    /// [MOB-2184] HOSTING.md documents the stop report's C layout, and the engine requires every C
    /// wrapper's re-declaration of it to keep the engine's field order: `repr(C)` lays the fields
    /// out in declaration order, so a reordered copy would compile cleanly and put each field where
    /// a host expects another one.
    #[test]
    fn the_c_stop_report_keeps_the_engines_layout() {
        use slipstream_core::ffi_handle::FfiSlipstreamStopReport as EngineReport;
        use std::mem::{align_of, offset_of, size_of};

        assert_eq!(
            size_of::<FfiSlipstreamStopReport>(),
            size_of::<EngineReport>()
        );
        assert_eq!(
            align_of::<FfiSlipstreamStopReport>(),
            align_of::<EngineReport>()
        );
        assert_eq!(
            offset_of!(FfiSlipstreamStopReport, settled),
            offset_of!(EngineReport, settled)
        );
        assert_eq!(
            offset_of!(FfiSlipstreamStopReport, drained),
            offset_of!(EngineReport, drained)
        );
        assert_eq!(
            offset_of!(FfiSlipstreamStopReport, settle_ms),
            offset_of!(EngineReport, settle_ms)
        );
        assert_eq!(
            offset_of!(FfiSlipstreamStopReport, drain_ms),
            offset_of!(EngineReport, drain_ms)
        );
    }

    /// [MOB-2184] A handle with no pass running has nothing to settle and nothing to drain, so its
    /// stop is quiescent. A stop that cannot run at all, here on a null handle, answers the
    /// all-zero report, which is not: a caller about to change the wallet refuses on it.
    #[test]
    fn a_stop_reports_what_it_found() {
        let (_dir, db_path) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
        // A handle dials nothing until a pass is spawned. Port 9 is the discard port, so a stray
        // connection would fail fast.
        let host = "127.0.0.1";
        let handle = unsafe {
            zcashlc_slipstream_open(
                db_path.as_ptr(),
                db_path.len(),
                host.as_ptr(),
                host.len(),
                9,
                false,
                NETWORK_ID_TESTNET,
                0, // unknown physical memory
            )
        };
        assert!(!handle.is_null(), "the handle must open");

        let report = unsafe { zcashlc_slipstream_stop(handle) };
        assert_eq!((report.settled, report.drained), (1, 1), "{report:?}");

        unsafe { zcashlc_slipstream_free(handle) };

        assert_eq!(
            unsafe { zcashlc_slipstream_stop(std::ptr::null_mut()) },
            FfiSlipstreamStopReport::default(),
            "a stop that cannot run reports neither wait as finished"
        );
    }

    /// Both FFI stops request interruption, preserve that request across passes, and can stop
    /// again after a new session re-arms the engine. Neither needs a network session to prove it.
    #[test]
    fn both_stop_entry_points_request_interruption_and_rearm_for_restart() {
        let stops: [unsafe extern "C" fn(*mut SlipstreamHandle) -> FfiSlipstreamStopReport; 2] = [
            zcashlc_slipstream_stop,
            zcashlc_slipstream_stop_for_wallet_change,
        ];
        for stop in stops {
            let (_dir, db_path) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
            // A handle dials nothing until a pass is spawned. Port 9 makes a stray connection fail.
            let host = "127.0.0.1";
            let handle = unsafe {
                zcashlc_slipstream_open(
                    db_path.as_ptr(),
                    db_path.len(),
                    host.as_ptr(),
                    host.len(),
                    9,
                    false,
                    NETWORK_ID_TESTNET,
                    0,
                )
            };
            assert!(!handle.is_null(), "the handle must open");
            // Each look is a fresh shared borrow, never held across an FFI call's mutable borrow.
            assert!(!unsafe { &*handle }.inner.progress.stop_requested());

            let report = unsafe { stop(handle) };
            assert_eq!((report.settled, report.drained), (1, 1));
            assert!(unsafe { &*handle }.inner.progress.stop_requested());
            assert!(unsafe { &*handle }.last_stop_at.lock().unwrap().is_some());

            unsafe { &*handle }.inner.progress.begin_pass();
            assert!(
                unsafe { &*handle }.inner.progress.stop_requested(),
                "a new pass must preserve the session's stop request"
            );
            unsafe { &*handle }.inner.progress.begin_session();
            assert!(
                !unsafe { &*handle }.inner.progress.stop_requested(),
                "a new session must clear the effect of the previous stop"
            );

            *unsafe { &*handle }.last_stop_at.lock().unwrap() = None;
            let report = unsafe { stop(handle) };
            assert_eq!((report.settled, report.drained), (1, 1));
            assert!(unsafe { &*handle }.inner.progress.stop_requested());
            assert!(unsafe { &*handle }.last_stop_at.lock().unwrap().is_some());

            unsafe { zcashlc_slipstream_free(handle) };
            let null_report = unsafe { stop(std::ptr::null_mut()) };
            assert_eq!(null_report, FfiSlipstreamStopReport::default());
        }
    }

    /// A transaction the wallet never stored, such as one `decrypt_and_store_transaction` skipped
    /// because it does not involve the wallet, must not report its trust as set: the update
    /// underneath would succeed on zero rows.
    #[test]
    fn trusting_a_transaction_the_wallet_did_not_store_fails() {
        use zcash_client_sqlite::wallet::init::init_wallet_db;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wallet.sqlite");
        let mut db = WalletDb::for_path(
            &path,
            NetworkParams::Standard(TestNetwork),
            SystemClock,
            system_rng(),
        )
        .expect("opens a fresh wallet db");
        init_wallet_db(&mut db, None).expect("initializes the wallet schema");

        let txid = TxId::from_bytes([0x5a; 32]);
        let error = set_trust_of_stored_transaction(&mut db, txid, true)
            .expect_err("an unknown transaction cannot be trusted");
        assert!(error.to_string().contains("not stored in this wallet"));
        assert!(db.get_transaction(txid).unwrap().is_none());
    }

    /// The tag is matched case-insensitively: a wallet that capitalizes it differently is still a
    /// Ledger account, exactly like [`crate::migration_engine::run_sizing`]'s Keystone match.
    #[test]
    fn a_ledger_tag_selects_a_single_change_output() {
        for tag in ["ledger", "Ledger", "LEDGER"] {
            let source = AccountSource::Imported {
                purpose: AccountPurpose::ViewOnly,
                key_source: Some(tag.to_string()),
            };
            let policy = change_split_policy(Some(&source));
            assert_eq!(
                policy.target_output_count(),
                NonZeroUsize::new(1).unwrap(),
                "a `{tag}` account must propose a single change output"
            );
            assert_eq!(
                policy.min_split_output_value(),
                None,
                "a `{tag}` account's single-output policy carries no minimum split value"
            );
        }
    }

    /// Everything not exactly `ledger` (case-insensitively) — a missing account, no tag, another
    /// wallet's tag, or a near-miss (leading space, suffix, product name) — keeps the crate's
    /// default note-splitting policy. The match is exact up to ASCII case: nothing is trimmed,
    /// prefixed, or substring-matched.
    #[test]
    fn every_other_account_keeps_the_note_splitting_policy() {
        let tagged = |key_source: Option<&str>| AccountSource::Imported {
            purpose: AccountPurpose::ViewOnly,
            key_source: key_source.map(str::to_string),
        };
        let sources = [
            None,
            Some(tagged(None)),
            Some(tagged(Some("zashi"))),
            Some(tagged(Some("keystone"))),
            Some(tagged(Some(" ledger"))),
            Some(tagged(Some("ledger2"))),
            Some(tagged(Some("ledger nano"))),
        ];
        for source in &sources {
            let policy = change_split_policy(source.as_ref());
            assert_eq!(
                policy.target_output_count(),
                NonZeroUsize::new(4).unwrap(),
                "{source:?} must keep the default note-splitting target of 4"
            );
            assert_eq!(
                policy.min_split_output_value(),
                Some(Zatoshis::const_from_u64(1000_0000)),
                "{source:?} must keep the default 0.1 ZEC minimum split value"
            );
        }
    }

    /// A silenced host (`.noLogging` on the Swift side) must silence the network stack and
    /// `zcash_client_backend` too — a `Targets` entry sets a crate's level, it doesn't cap it,
    /// so a naive `.with_target(crate, LevelFilter::WARN)` would keep emitting WARN events from
    /// these crates even when the host asked for nothing at all.
    #[test]
    fn log_targets_host_off_disables_network_and_backend_targets() {
        let targets = log_targets(LevelFilter::OFF);
        assert!(
            !targets.would_enable("h2", &Level::ERROR),
            "h2 must not log ERROR when the host asked for no logging at all"
        );
        assert!(
            !targets.would_enable("h2", &Level::WARN),
            "h2 must not log WARN when the host asked for no logging at all"
        );
        assert!(
            !targets.would_enable("zcash_client_backend", &Level::WARN),
            "zcash_client_backend must not log WARN when the host asked for no logging at all"
        );
    }

    /// `.default(.error)` on the Swift side must still let the capped crates report their own
    /// ERROR events; only their WARN level (or below) should give way to the stricter host level.
    #[test]
    fn log_targets_host_error_caps_network_crate_at_error() {
        let targets = log_targets(LevelFilter::ERROR);
        assert!(
            targets.would_enable("rustls", &Level::ERROR),
            "rustls must still log ERROR when the host asked for ERROR"
        );
        assert!(
            !targets.would_enable("rustls", &Level::WARN),
            "rustls must not log WARN when the host asked for ERROR only"
        );
    }

    /// A permissive host (DEBUG or more) must not pull the capped crates up past WARN, but must
    /// leave engine targets (outside the capped seven) following the host level directly.
    #[test]
    fn log_targets_host_debug_leaves_capped_crate_at_warn_and_engine_at_host_level() {
        let targets = log_targets(LevelFilter::DEBUG);
        assert!(
            targets.would_enable("hyper", &Level::WARN),
            "hyper must still log WARN when the host asked for DEBUG"
        );
        assert!(
            !targets.would_enable("hyper", &Level::INFO),
            "hyper must stay capped at WARN even when the host asked for DEBUG"
        );
        assert!(
            targets.would_enable("zodl_slipstream", &Level::DEBUG),
            "an uncapped engine target must follow the host's DEBUG level"
        );
    }

    /// Same shape one rung down: INFO host still caps the network stack at WARN, while an
    /// engine target (not one of the seven) follows the host level directly.
    #[test]
    fn log_targets_host_info_leaves_capped_crate_at_warn_and_engine_at_host_level() {
        let targets = log_targets(LevelFilter::INFO);
        assert!(
            targets.would_enable("tower", &Level::WARN),
            "tower must still log WARN when the host asked for INFO"
        );
        assert!(
            targets.would_enable("zodl_slipstream", &Level::INFO),
            "an uncapped engine target must follow the host's INFO level"
        );
    }

    /// Most of `pasta_curves` 0.6.1's speedup is its assembly field arithmetic, which it selects
    /// only when the `asm` feature is enabled; without the feature it silently falls back to the
    /// portable arithmetic, so this is what notices the feature going missing. Apple's x86-64
    /// targets have no assembly backend, so the test runs on arm64 only.
    #[test]
    #[cfg(target_arch = "aarch64")]
    fn pasta_curves_runs_its_aarch64_assembly_backend() {
        assert_eq!(pasta_curves::BACKEND, "aarch64");
    }

    // ── The account that shares a viewing key component ──────────────────────────────────────

    /// The seed of the key the overlap tests import first. A throwaway: it holds no funds.
    const OVERLAP_BASE_SEED: [u8; 32] = [7; 32];

    /// A second throwaway seed, unrelated to [`OVERLAP_BASE_SEED`].
    const OVERLAP_OTHER_SEED: [u8; 32] = [9; 32];

    /// The encoded UFVK of ZIP 32 account 0 of `seed` on `network`. It carries a P2PKH, a Sapling
    /// and an Orchard item.
    fn seed_ufvk(network: &impl Parameters, seed: &[u8; 32]) -> String {
        UnifiedSpendingKey::from_seed(network, seed, zip32::AccountId::ZERO)
            .expect("a spending key derives")
            .to_unified_full_viewing_key()
            .encode(network)
            .expect("the UFVK encodes")
    }

    /// The testnet key the overlap tests import first.
    fn overlap_base_ufvk() -> String {
        seed_ufvk(&TestNetwork, &OVERLAP_BASE_SEED)
    }

    /// A testnet key that shares no item with [`overlap_base_ufvk`].
    fn overlap_other_ufvk() -> String {
        seed_ufvk(&TestNetwork, &OVERLAP_OTHER_SEED)
    }

    fn is_orchard(item: &unified::Uitem<unified::Fvk>) -> bool {
        matches!(item, unified::Uitem::Data(unified::Fvk::Orchard(_)))
    }

    fn is_sapling(item: &unified::Uitem<unified::Fvk>) -> bool {
        matches!(item, unified::Uitem::Data(unified::Fvk::Sapling(_)))
    }

    fn is_p2pkh(item: &unified::Uitem<unified::Fvk>) -> bool {
        matches!(item, unified::Uitem::Data(unified::Fvk::P2pkh(_)))
    }

    /// The items of the UFVK `encoding` that `keep` accepts.
    fn ufvk_items(
        encoding: &str,
        keep: impl Fn(&unified::Uitem<unified::Fvk>) -> bool,
    ) -> Vec<unified::Uitem<unified::Fvk>> {
        let (_, _, ufvk) = unified::Ufvk::decode(encoding).expect("the UFVK decodes");
        ufvk.items_as_parsed()
            .iter()
            .filter(|item| keep(item))
            .cloned()
            .collect()
    }

    /// Re-encodes the UFVK `encoding` with only the items `keep` accepts, followed by `extra`.
    fn rebuild_ufvk(
        encoding: &str,
        keep: impl Fn(&unified::Uitem<unified::Fvk>) -> bool,
        extra: Vec<unified::Uitem<unified::Fvk>>,
    ) -> String {
        let (network, revision, _) = unified::Ufvk::decode(encoding).expect("the UFVK decodes");
        let items = ufvk_items(encoding, keep)
            .into_iter()
            .chain(extra)
            .collect();
        unified::Ufvk::try_from_items(revision, items)
            .expect("the items form a UFVK")
            .encode(&network)
    }

    /// The base key's `shared` item alone, with its other items taken from the unrelated key.
    fn sharing_only(shared: fn(&unified::Uitem<unified::Fvk>) -> bool) -> String {
        rebuild_ufvk(
            &overlap_base_ufvk(),
            shared,
            ufvk_items(&overlap_other_ufvk(), |item| !shared(item)),
        )
    }

    /// The birthday the overlap tests import with: the block before NU5 activation on testnet,
    /// with empty note commitment trees.
    fn overlap_birthday() -> AccountBirthday {
        let nu5 = TestNetwork
            .activation_height(NetworkUpgrade::Nu5)
            .expect("NU5 is active on testnet");
        AccountBirthday::from_parts(
            zcash_client_backend::data_api::chain::ChainState::empty(nu5 - 1, BlockHash([0; 32])),
            None,
        )
    }

    /// An initialized, empty testnet wallet database in a fresh temporary directory, with the
    /// read-write handle the tests import through.
    struct OverlapWallet {
        db: WalletDb<rusqlite::Connection, NetworkParams, SystemClock, SystemRng>,
        path: std::path::PathBuf,
        // Declared last, so the handle closes before the directory is removed.
        dir: tempfile::TempDir,
    }

    impl OverlapWallet {
        fn new() -> Self {
            use zcash_client_sqlite::wallet::init::init_wallet_db;

            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("wallet.sqlite");
            let mut db = WalletDb::for_path(
                &path,
                NetworkParams::Standard(TestNetwork),
                SystemClock,
                system_rng(),
            )
            .expect("opens a fresh wallet db");
            init_wallet_db(&mut db, None).expect("initializes the wallet schema");
            OverlapWallet { db, path, dir }
        }

        /// Imports the UFVK `encoding` as a view-only account.
        fn import(
            &mut self,
            encoding: &str,
        ) -> Result<zcash_client_sqlite::wallet::Account, SqliteClientError> {
            let ufvk = UnifiedFullViewingKey::decode(&TestNetwork, encoding)
                .expect("the test UFVK decodes");
            self.db.import_account_ufvk(
                "overlap",
                &ufvk,
                &overlap_birthday(),
                AccountPurpose::ViewOnly,
                None,
            )
        }

        /// Asks [`zcashlc_find_account_key_overlap`] what importing `encoding` would do.
        fn find_overlap(&self, encoding: &str) -> Result<ReportedOverlap, String> {
            find_overlap(&self.path, encoding, NETWORK_ID_TESTNET)
        }
    }

    /// What a [`zcashlc_find_account_key_overlap`] call returned, copied out of the struct it
    /// allocated.
    #[derive(Debug)]
    struct ReportedOverlap {
        kind: ffi::AccountKeyOverlapKind,
        /// All zero when the reported account is [`ffi::Account::NOT_FOUND`].
        account_uuid: [u8; 16],
    }

    /// Calls [`zcashlc_find_account_key_overlap`] on the wallet database at `db_path`, then frees
    /// what it returned. A null return is the `Err` of the last error message. The last error is
    /// cleared first, so that message was set by this call.
    fn find_overlap(
        db_path: &Path,
        ufvk: impl Into<Vec<u8>>,
        network_id: u32,
    ) -> Result<ReportedOverlap, String> {
        let db_data = db_path.as_os_str().as_bytes();
        let ufvk = CString::new(ufvk).expect("the input has no interior NUL");
        zcashlc_clear_last_error();
        let ptr = unsafe {
            zcashlc_find_account_key_overlap(
                db_data.as_ptr(),
                db_data.len(),
                ufvk.as_ptr(),
                network_id,
            )
        };
        if ptr.is_null() {
            return Err(last_error_message());
        }
        let reported = unsafe {
            ReportedOverlap {
                kind: (*ptr).kind,
                account_uuid: (*ptr).account.uuid_bytes(),
            }
        };
        unsafe { ffi::zcashlc_free_account_key_overlap(ptr) };
        Ok(reported)
    }

    /// The last error message set on this thread, read through the C entry points.
    fn last_error_message() -> String {
        let len = zcashlc_last_error_length();
        assert!(len > 0, "a last error must be set");
        let mut buf = vec![0u8; len as usize];
        let written = unsafe { zcashlc_error_message_utf8(buf.as_mut_ptr().cast::<c_char>(), len) };
        // A failed copy leaves the buffer zeroed, which would read as an empty message that
        // trivially contains no part of the key.
        assert_eq!(written, len, "the whole message must be copied");
        CStr::from_bytes_until_nul(&buf)
            .expect("the message is NUL-terminated")
            .to_string_lossy()
            .into_owned()
    }

    /// Imports `existing` into a fresh wallet, asks the FFI what importing `candidate` would do,
    /// then imports `candidate` and asserts that the import does what the FFI said. The
    /// classification is checked against `zcash_client_sqlite` itself, not only against the
    /// predicates it mirrors. Returns the reported kind.
    fn overlap_of(existing: &str, candidate: &str) -> ffi::AccountKeyOverlapKind {
        let mut wallet = OverlapWallet::new();
        let existing_id = wallet
            .import(existing)
            .expect("imports the existing key")
            .id();
        let existing_uuid = existing_id.expose_uuid().into_bytes();

        let reported = wallet.find_overlap(candidate).expect("the lookup succeeds");
        let imported = wallet.import(candidate);
        match reported.kind {
            ffi::AccountKeyOverlapKind::None => {
                assert_eq!(reported.account_uuid, [0; 16], "no account is reported");
                let account = imported.expect("a key sharing no component imports as an account");
                assert_ne!(account.id(), existing_id, "the import must add an account");
            }
            ffi::AccountKeyOverlapKind::WouldUpgrade => {
                assert_eq!(reported.account_uuid, existing_uuid, "reports the account");
                let account = imported.expect("an upgrading key imports");
                assert_eq!(
                    account.id(),
                    existing_id,
                    "the upgrade must reuse the account"
                );
                let candidate_ufvk = UnifiedFullViewingKey::decode(&TestNetwork, candidate)
                    .expect("the candidate decodes");
                assert_eq!(
                    account
                        .ufvk()
                        .expect("the account has a UFVK")
                        .encode(&TestNetwork)
                        .expect("the upgraded UFVK encodes"),
                    candidate_ufvk
                        .encode(&TestNetwork)
                        .expect("the candidate encodes"),
                    "the upgrade must replace the account's viewing key with the candidate"
                );
                assert_eq!(wallet.db.get_account_ids().expect("lists").len(), 1);
            }
            ffi::AccountKeyOverlapKind::AlreadyImported
            | ffi::AccountKeyOverlapKind::Conflicting => {
                assert_eq!(reported.account_uuid, existing_uuid, "reports the account");
                assert!(
                    matches!(
                        imported,
                        Err(SqliteClientError::AccountCollision(id)) if id == existing_id
                    ),
                    "expected an account collision on the existing account for {:?}",
                    reported.kind
                );
            }
            ffi::AccountKeyOverlapKind::MultipleAccounts => {
                panic!("a wallet with a single account cannot match several")
            }
        }
        reported.kind
    }

    /// The kind values are part of the C contract of [`zcashlc_find_account_key_overlap`].
    #[test]
    fn overlap_kind_values_match_the_ffi_contract() {
        assert_eq!(ffi::AccountKeyOverlapKind::None as u32, 0);
        assert_eq!(ffi::AccountKeyOverlapKind::AlreadyImported as u32, 1);
        assert_eq!(ffi::AccountKeyOverlapKind::WouldUpgrade as u32, 2);
        assert_eq!(ffi::AccountKeyOverlapKind::Conflicting as u32, 3);
        assert_eq!(ffi::AccountKeyOverlapKind::MultipleAccounts as u32, 4);
    }

    #[test]
    fn overlap_none_for_an_unrelated_key() {
        assert_eq!(
            overlap_of(&overlap_base_ufvk(), &overlap_other_ufvk()),
            ffi::AccountKeyOverlapKind::None
        );
    }

    #[test]
    fn overlap_already_imported_for_the_identical_key() {
        let base = overlap_base_ufvk();
        assert_eq!(
            overlap_of(&base, &base),
            ffi::AccountKeyOverlapKind::AlreadyImported
        );
    }

    /// An Orchard-only key whose Orchard item belongs to an existing full key adds nothing to it.
    #[test]
    fn overlap_already_imported_for_a_subset_key() {
        let base = overlap_base_ufvk();
        let orchard_only = rebuild_ufvk(&base, is_orchard, vec![]);
        assert_eq!(
            overlap_of(&base, &orchard_only),
            ffi::AccountKeyOverlapKind::AlreadyImported
        );
    }

    /// The full key of an Orchard-only account carries the account's Orchard item and more, so
    /// importing it widens that account instead of adding one.
    #[test]
    fn overlap_would_upgrade_for_a_superset_key() {
        let base = overlap_base_ufvk();
        let orchard_only = rebuild_ufvk(&base, is_orchard, vec![]);
        assert_eq!(
            overlap_of(&orchard_only, &base),
            ffi::AccountKeyOverlapKind::WouldUpgrade
        );
    }

    /// A Sapling item's incoming viewing key is its diversifier key and `ivk`, so a key whose
    /// Sapling item differs only in its outgoing viewing key matches the same account. The
    /// account's viewing key does not cover the changed outgoing viewing key, so the import
    /// replaces it.
    #[test]
    fn overlap_would_upgrade_for_a_key_differing_only_in_the_sapling_ovk() {
        let base = overlap_base_ufvk();
        let changed_sapling = ufvk_items(&base, is_sapling)
            .into_iter()
            .map(|item| match item {
                unified::Uitem::Data(unified::Fvk::Sapling(mut bytes)) => {
                    // The item is `ak || nk || ovk || dk`, 32 bytes each.
                    for byte in &mut bytes[64..96] {
                        *byte ^= 0xff;
                    }
                    unified::Uitem::Data(unified::Fvk::Sapling(bytes))
                }
                other => other,
            })
            .collect();
        let candidate = rebuild_ufvk(&base, |item| !is_sapling(item), changed_sapling);
        assert_ne!(candidate, base);
        assert_eq!(
            overlap_of(&base, &candidate),
            ffi::AccountKeyOverlapKind::WouldUpgrade
        );
    }

    /// A key that shares only its P2PKH item with an account, its shielded items coming from an
    /// unrelated key, conflicts with that account.
    #[test]
    fn overlap_conflicting_for_a_partial_share() {
        assert_eq!(
            overlap_of(&overlap_base_ufvk(), &sharing_only(is_p2pkh)),
            ffi::AccountKeyOverlapKind::Conflicting
        );
    }

    /// The same holds for a key that shares only its Orchard item, or only its Sapling item.
    #[test]
    fn overlap_conflicting_for_a_shielded_item_shared_alone() {
        for shared in [is_orchard, is_sapling] {
            assert_eq!(
                overlap_of(&overlap_base_ufvk(), &sharing_only(shared)),
                ffi::AccountKeyOverlapKind::Conflicting
            );
        }
    }

    /// A key whose Orchard item belongs to one account and whose Sapling item belongs to another
    /// matches both. The FFI reports kind 4 with no account, and the import fails on the same
    /// lookup.
    #[test]
    fn overlap_multiple_accounts_reports_kind_4() {
        let base = overlap_base_ufvk();
        let other = overlap_other_ufvk();
        let mut wallet = OverlapWallet::new();
        wallet.import(&base).expect("imports the first key");
        wallet.import(&other).expect("imports the second key");
        let candidate = rebuild_ufvk(&base, is_orchard, ufvk_items(&other, is_sapling));

        let reported = wallet
            .find_overlap(&candidate)
            .expect("the lookup succeeds");
        assert_eq!(reported.kind, ffi::AccountKeyOverlapKind::MultipleAccounts);
        assert_eq!(reported.kind as u32, 4);
        assert_eq!(reported.account_uuid, [0; 16], "no account is reported");

        // This also pins the librustzcash message that `MULTIPLE_ACCOUNTS_MATCHED_UIVK` matches.
        let error = wallet.import(&candidate).expect_err("the import fails");
        assert!(
            matches!(
                &error,
                SqliteClientError::CorruptedData(msg) if msg == MULTIPLE_ACCOUNTS_MATCHED_UIVK
            ),
            "{error}"
        );
        assert_eq!(wallet.db.get_account_ids().expect("lists").len(), 2);
    }

    /// A key encoded for the other network is refused as one. The key of the same seed on the
    /// other network shares no item with the account either.
    #[test]
    fn overlap_ignores_keys_of_the_other_network() {
        let mut wallet = OverlapWallet::new();
        wallet
            .import(&overlap_base_ufvk())
            .expect("imports the existing key");

        let mainnet_encoding = seed_ufvk(&MainNetwork, &OVERLAP_BASE_SEED);
        let message = wallet
            .find_overlap(&mainnet_encoding)
            .expect_err("a mainnet key is refused on testnet");
        assert!(message.contains("another network"), "{message}");

        let (_, mainnet_ufvk) = derivation::decode_ufvk(&MainNetwork, &mainnet_encoding)
            .expect("the key decodes on mainnet");
        let (kind, account) =
            find_account_key_overlap(&wallet.db, &mainnet_ufvk).expect("the lookup succeeds");
        assert_eq!(kind, ffi::AccountKeyOverlapKind::None);
        assert!(account.is_none());
    }

    /// Whitespace around the key is ignored, as `zcashlc_describe_unified_full_viewing_key`
    /// ignores it.
    #[test]
    fn overlap_ignores_whitespace_around_the_key() {
        let mut wallet = OverlapWallet::new();
        let base = overlap_base_ufvk();
        wallet.import(&base).expect("imports the existing key");

        let reported = wallet
            .find_overlap(&format!(" \n{base}\t "))
            .expect("the lookup succeeds");
        assert_eq!(reported.kind, ffi::AccountKeyOverlapKind::AlreadyImported);
    }

    /// Only the lookup failure for several matching accounts is a kind. Every other failure is an
    /// error that names it: a missing wallet database, which is opened read-only and so is not
    /// created; a wallet without the accounts table; and an account whose stored key does not
    /// decode for the network asked for.
    #[test]
    fn overlap_reports_every_other_failure_as_an_error() {
        let mut wallet = OverlapWallet::new();
        let base = overlap_base_ufvk();
        wallet.import(&base).expect("imports the existing key");

        let missing = wallet.dir.path().join("missing.sqlite");
        let message = find_overlap(&missing, base.as_str(), NETWORK_ID_TESTNET)
            .expect_err("a missing wallet database fails the lookup");
        assert!(message.contains("read-only"), "{message}");
        assert!(!missing.exists(), "the lookup must not create the database");

        let uninitialized = wallet.dir.path().join("uninitialized.sqlite");
        std::fs::File::create(&uninitialized).expect("creates an empty database file");
        let message = find_overlap(&uninitialized, base.as_str(), NETWORK_ID_TESTNET)
            .expect_err("a wallet without the accounts table fails the lookup");
        assert!(message.contains("no such table"), "{message}");

        // The same items encoded for mainnet match the testnet account, whose stored key then
        // does not decode for mainnet.
        let (_, _, container) = unified::Ufvk::decode(&base).expect("the base key decodes");
        let base_on_mainnet = container.encode(&NetworkType::Main);
        let message = find_overlap(&wallet.path, base_on_mainnet, NETWORK_ID_MAINNET)
            .expect_err("an account whose stored key does not decode fails the lookup");
        assert!(message.contains("Could not decode"), "{message}");
    }

    /// Asserts that `message` contains no 16-character slice of `input`, compared
    /// case-insensitively.
    fn assert_no_echo(message: &str, input: &[u8], case: &str) {
        let message = message.to_lowercase();
        let input: Vec<char> = String::from_utf8_lossy(input)
            .to_lowercase()
            .chars()
            .collect();
        assert!(input.len() >= 16, "{case}: the input is too short to check");
        for (offset, window) in input.windows(16).enumerate() {
            let slice: String = window.iter().collect();
            assert!(
                !message.contains(&slice),
                "the error for {case} echoes the input at offset {offset}"
            );
        }
    }

    /// Every failure that receives the key leaves a last error that never contains any part of
    /// it.
    #[test]
    fn overlap_errors_never_contain_the_input() {
        let mut wallet = OverlapWallet::new();
        let base = overlap_base_ufvk();
        wallet.import(&base).expect("imports the existing key");

        let mut bad_checksum = base.clone();
        let last = bad_checksum.pop().expect("the key is not empty");
        bad_checksum.push(if last == 'q' { 'p' } else { 'q' });
        let uivk = UnifiedFullViewingKey::decode(&TestNetwork, &base)
            .expect("the base key decodes")
            .to_unified_incoming_viewing_key()
            .encode(&TestNetwork)
            .expect("the UIVK encodes");
        let (_, _, container) = unified::Ufvk::decode(&base).expect("the base key decodes");
        let base_on_mainnet = container.encode(&NetworkType::Main);
        let missing = wallet.dir.path().join("missing.sqlite");
        let uninitialized = wallet.dir.path().join("uninitialized.sqlite");
        std::fs::File::create(&uninitialized).expect("creates an empty database file");

        let cases: Vec<(&Path, Vec<u8>, u32, &str)> = vec![
            (
                wallet.path.as_path(),
                format!("uviewtest1{}", "thisisnotbech32payloadbio".repeat(4)).into_bytes(),
                NETWORK_ID_TESTNET,
                "garbage",
            ),
            (
                wallet.path.as_path(),
                bad_checksum.into_bytes(),
                NETWORK_ID_TESTNET,
                "a bad checksum",
            ),
            (
                wallet.path.as_path(),
                uivk.into_bytes(),
                NETWORK_ID_TESTNET,
                "an incoming viewing key",
            ),
            (
                wallet.path.as_path(),
                seed_ufvk(&MainNetwork, &OVERLAP_BASE_SEED).into_bytes(),
                NETWORK_ID_TESTNET,
                "a key for the other network",
            ),
            (
                wallet.path.as_path(),
                [base.as_bytes(), &[0xff]].concat(),
                NETWORK_ID_TESTNET,
                "input that is not UTF-8",
            ),
            (
                wallet.path.as_path(),
                base.clone().into_bytes(),
                99,
                "an invalid network id",
            ),
            (
                missing.as_path(),
                base.clone().into_bytes(),
                NETWORK_ID_TESTNET,
                "a missing database",
            ),
            (
                uninitialized.as_path(),
                base.clone().into_bytes(),
                NETWORK_ID_TESTNET,
                "a database without the accounts table",
            ),
            (
                wallet.path.as_path(),
                base_on_mainnet.into_bytes(),
                NETWORK_ID_MAINNET,
                "a stored key that does not decode",
            ),
        ];
        for (db_path, input, network_id, case) in cases {
            let message = find_overlap(db_path, input.clone(), network_id).expect_err(case);
            assert_no_echo(&message, &input, case);
        }

        // A null key is refused too, with a last error.
        let db_data = wallet.path.as_os_str().as_bytes();
        zcashlc_clear_last_error();
        let ptr = unsafe {
            zcashlc_find_account_key_overlap(
                db_data.as_ptr(),
                db_data.len(),
                std::ptr::null(),
                NETWORK_ID_TESTNET,
            )
        };
        assert!(ptr.is_null());
        assert!(zcashlc_last_error_length() > 0, "a last error must be set");
    }

    #[test]
    fn free_account_key_overlap_accepts_null() {
        unsafe { ffi::zcashlc_free_account_key_overlap(std::ptr::null_mut()) };
    }

    // ── Decode errors never contain the key ──────────────────────────────────────────────────

    /// The whole error of a UFVK that does not decode.
    const UFVK_DECODE_ERROR: &str = "The value did not decode as a valid UFVK";

    /// What the decode error tests give an entry point that takes a testnet UFVK: a string that
    /// is no key at all, and a real key for the other network, which is what a user who pastes
    /// the wrong wallet's key would send.
    fn undecodable_testnet_ufvks() -> [(String, &'static str); 2] {
        [
            (
                format!("uviewtest1{}", "notakeypadding".repeat(5)),
                "a string that is no key",
            ),
            (
                seed_ufvk(&MainNetwork, &OVERLAP_BASE_SEED),
                "a key for the other network",
            ),
        ]
    }

    /// An import refused because its key does not decode leaves a last error that holds no part
    /// of the key. The error is one fixed sentence, so it cannot carry what the decoder reports
    /// about the key either.
    #[test]
    fn import_account_ufvk_error_omits_the_input() {
        let (_dir, db_path) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
        let treestate = crate::test_support::synthetic_tree_state(1_000_000);
        let account_name = CString::new("account").expect("the name has no interior NUL");

        for (input, case) in undecodable_testnet_ufvks() {
            let ufvk = CString::new(input.as_str()).expect("the input has no interior NUL");
            zcashlc_clear_last_error();
            let account = unsafe {
                zcashlc_import_account_ufvk(
                    db_path.as_ptr(),
                    db_path.len(),
                    ufvk.as_ptr(),
                    treestate.as_ptr(),
                    treestate.len(),
                    -1, // no recover-until height
                    NETWORK_ID_TESTNET,
                    1, // view-only
                    account_name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    u32::MAX, // no ZIP 32 account index
                )
            };

            assert!(account.is_null(), "{case} must not import an account");
            let message = last_error_message();
            assert_no_echo(&message, input.as_bytes(), case);
            assert_eq!(message, UFVK_DECODE_ERROR, "{case}");
        }
    }

    /// A sync started with a key that does not decode leaves a last error that holds no part of
    /// the key, and no part of what the decoder reports about it.
    #[test]
    fn slipstream_start_ufvk_error_omits_the_input() {
        let (_dir, db_path) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
        // A handle dials nothing until a pass is spawned, and a start that cannot decode its key
        // never spawns one. Port 9 is the discard port, so a stray connection would fail fast.
        let host = "127.0.0.1";
        let handle = unsafe {
            zcashlc_slipstream_open(
                db_path.as_ptr(),
                db_path.len(),
                host.as_ptr(),
                host.len(),
                9,
                false,
                NETWORK_ID_TESTNET,
                0, // unknown physical memory
            )
        };
        assert!(!handle.is_null(), "the handle must open");

        for (input, case) in undecodable_testnet_ufvks() {
            zcashlc_clear_last_error();
            let started = unsafe {
                zcashlc_slipstream_start(
                    handle,
                    input.as_ptr(),
                    input.len(),
                    1_000_000,
                    std::ptr::null(),
                    0,
                )
            };

            assert!(!started, "{case} must not start a sync");
            let message = last_error_message();
            assert_no_echo(&message, input.as_bytes(), case);
            assert_eq!(message, UFVK_DECODE_ERROR, "{case}");
        }

        unsafe { zcashlc_slipstream_free(handle) };
    }

    // ── Renaming an account ──────────────────────────────────────────────────────────────────

    /// The name the rename tests give an account. Its emoji lies outside the Basic Multilingual
    /// Plane, so the name crosses the FFI as multi-byte UTF-8 in both directions.
    const RENAMED_ACCOUNT_NAME: &str = "Renamed account 🔐";

    /// The name `temp_wallet_db_with_account` imports its account with.
    const FIXTURE_ACCOUNT_NAME: &str = "voting";

    /// A testnet wallet database holding one view-only account, with the uuid of that account.
    fn wallet_with_account() -> (tempfile::TempDir, String, [u8; 16]) {
        let (dir, db_path, account_uuid) =
            crate::test_support::temp_wallet_db_with_account(NETWORK_ID_TESTNET);
        let account_uuid = Uuid::parse_str(&account_uuid)
            .expect("the fixture reports a uuid")
            .into_bytes();
        (dir, db_path, account_uuid)
    }

    /// Calls [`zcashlc_set_account_name`] on the testnet wallet database at `db_path`, passing a
    /// null pointer for a `None` name. The last error is cleared first, so an error it leaves was
    /// set by this call.
    fn set_account_name(db_path: &str, account_uuid: &[u8; 16], name: Option<&CStr>) -> bool {
        zcashlc_clear_last_error();
        unsafe {
            zcashlc_set_account_name(
                db_path.as_ptr(),
                db_path.len(),
                NETWORK_ID_TESTNET,
                account_uuid.as_ptr(),
                name.map_or(std::ptr::null(), CStr::as_ptr),
            )
        }
    }

    /// The name of the account `account_uuid`, read through [`zcashlc_get_account`], which is
    /// how the Swift SDK reads each account it lists.
    fn stored_account_name(db_path: &str, account_uuid: &[u8; 16]) -> Option<String> {
        let account = unsafe {
            zcashlc_get_account(
                db_path.as_ptr(),
                db_path.len(),
                NETWORK_ID_TESTNET,
                account_uuid.as_ptr(),
            )
        };
        assert!(!account.is_null(), "the account is read");
        let name = unsafe { (*account).account_name() };
        unsafe { ffi::zcashlc_free_account(account) };
        name
    }

    #[test]
    fn set_account_name_replaces_the_name_of_the_account() {
        let (_dir, db_path, account_uuid) = wallet_with_account();
        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(FIXTURE_ACCOUNT_NAME)
        );

        let name = CString::new(RENAMED_ACCOUNT_NAME).expect("the name has no interior NUL");
        assert!(set_account_name(&db_path, &account_uuid, Some(&name)));

        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(RENAMED_ACCOUNT_NAME)
        );
    }

    /// An account the wallet does not hold is refused with a last error, and the account the
    /// wallet does hold keeps its name.
    #[test]
    fn set_account_name_refuses_an_unknown_account() {
        let (_dir, db_path, account_uuid) = wallet_with_account();
        let unknown = [0x07; 16];
        assert_ne!(unknown, account_uuid);

        let name = CString::new(RENAMED_ACCOUNT_NAME).expect("the name has no interior NUL");
        assert!(!set_account_name(&db_path, &unknown, Some(&name)));

        let message = last_error_message();
        assert!(
            message.contains("does not belong to this wallet"),
            "{message}"
        );
        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(FIXTURE_ACCOUNT_NAME)
        );
    }

    /// A name that is not UTF-8 is refused with a last error, and the account keeps its name.
    #[test]
    fn set_account_name_refuses_a_name_that_is_not_utf8() {
        let (_dir, db_path, account_uuid) = wallet_with_account();
        let name = c"Renamed \xff";

        assert!(!set_account_name(&db_path, &account_uuid, Some(name)));

        let message = last_error_message();
        assert!(message.contains("utf-8"), "{message}");
        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(FIXTURE_ACCOUNT_NAME)
        );
    }

    /// A wallet database that does not exist is refused, and the rename does not create it, for
    /// instance when a wipe deleted the database while the rename was waiting for it.
    #[test]
    fn set_account_name_does_not_create_a_missing_wallet_database() {
        let (dir, _db_path, account_uuid) = wallet_with_account();
        let missing = dir.path().join("missing.sqlite");
        let missing_path = missing.to_str().expect("the temporary path is UTF-8");
        let name = CString::new(RENAMED_ACCOUNT_NAME).expect("the name has no interior NUL");

        assert!(!set_account_name(missing_path, &account_uuid, Some(&name)));

        let message = last_error_message();
        assert!(
            message.contains("does not exist or cannot be opened"),
            "{message}"
        );
        assert!(!missing.exists(), "the rename must not create the database");
    }

    /// An empty name is refused with a last error, and the account keeps its name.
    #[test]
    fn set_account_name_refuses_an_empty_name() {
        let (_dir, db_path, account_uuid) = wallet_with_account();

        assert!(!set_account_name(&db_path, &account_uuid, Some(c"")));

        assert_eq!(last_error_message(), "the account name is empty");
        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(FIXTURE_ACCOUNT_NAME)
        );
    }

    /// A null name is refused with a last error instead of being read, and the account keeps its
    /// name.
    #[test]
    fn set_account_name_refuses_a_null_name() {
        let (_dir, db_path, account_uuid) = wallet_with_account();

        assert!(!set_account_name(&db_path, &account_uuid, None));

        assert_eq!(last_error_message(), "no account name was supplied");
        assert_eq!(
            stored_account_name(&db_path, &account_uuid).as_deref(),
            Some(FIXTURE_ACCOUNT_NAME)
        );
    }

    // ----- zcashlc_check_transaction_submittable -----
    //
    // The check judges a raw transaction against the next block, the one after the higher of the
    // wallet's chain tip and the height the submission server reports. Mainnet activates NU7 at
    // 3,543,405, so the next block is under NU6.3 up to a server at 3,543,403 and under NU7 from
    // a server at 3,543,404 on.

    /// The wallet database of a test, kept in a directory that goes away with the test.
    struct SubmissionFixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        network_id: u32,
    }

    impl SubmissionFixture {
        /// An initialized wallet database on the network `network_id` names, with its chain tip at
        /// `tip`, or with no chain tip at all.
        fn new(network_id: u32, tip: Option<u32>) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("wallet.sqlite");
            let fixture = SubmissionFixture {
                _dir: dir,
                path,
                network_id,
            };
            let path_bytes = fixture.path_bytes();
            let init = unsafe {
                zcashlc_init_data_database(
                    path_bytes.as_ptr(),
                    path_bytes.len(),
                    std::ptr::null(),
                    0,
                    network_id,
                )
            };
            assert_eq!(init, 0, "the wallet database initializes");
            if let Some(tip) = tip {
                fixture.set_tip(tip);
            }
            fixture
        }

        fn mainnet(tip: u32) -> Self {
            Self::new(NETWORK_ID_MAINNET, Some(tip))
        }

        fn path_bytes(&self) -> &[u8] {
            self.path.to_str().expect("a utf-8 path").as_bytes()
        }

        /// Moves the wallet's chain tip to `tip`. A wallet's tip only moves forward.
        fn set_tip(&self, tip: u32) {
            let path_bytes = self.path_bytes();
            assert!(
                unsafe {
                    zcashlc_update_chain_tip(
                        path_bytes.as_ptr(),
                        path_bytes.len(),
                        tip as i32,
                        self.network_id,
                    )
                },
                "the chain tip updates"
            );
        }

        /// What the submission check answers for `raw` with the server at `server_height`.
        fn check(&self, raw: &[u8], server_height: i64) -> i32 {
            check_submittable_at(self.path_bytes(), self.network_id, raw, server_height)
        }
    }

    fn check_submittable_at(
        db_data: &[u8],
        network_id: u32,
        raw: &[u8],
        server_height: i64,
    ) -> i32 {
        unsafe {
            zcashlc_check_transaction_submittable(
                db_data.as_ptr(),
                db_data.len(),
                network_id,
                raw.as_ptr(),
                raw.len(),
                server_height,
            )
        }
    }

    /// The wire encoding of a transaction with no inputs or outputs, in the format of `version`,
    /// built for `branch` and expiring at `expiry`.
    fn empty_transaction(version: TxVersion, branch: BranchId, expiry: u32) -> Vec<u8> {
        use zcash_primitives::transaction::{Authorized, TransactionData};

        let expiry = BlockHeight::from_u32(expiry);
        let data = match version {
            TxVersion::V6 => TransactionData::<Authorized>::from_parts_v6(
                branch, 0, expiry, None, None, None, None,
            ),
            TxVersion::V7 => TransactionData::<Authorized>::from_parts_v7_balanced(
                branch,
                0,
                expiry,
                ZatBalance::zero(),
                |_| None,
                Zatoshis::ZERO,
                None,
                None,
                None,
                None,
            )
            .expect("an empty v7 transaction balances"),
            version => TransactionData::<Authorized>::from_parts(
                version, branch, 0, expiry, None, None, None, None,
            )
            .expect("an empty transaction balances"),
        };
        let mut raw = Vec::new();
        data.freeze()
            .expect("the empty transaction freezes")
            .write(&mut raw)
            .expect("the empty transaction serializes");
        raw
    }

    fn empty_v6_transaction(branch: BranchId, expiry: u32) -> Vec<u8> {
        empty_transaction(TxVersion::V6, branch, expiry)
    }

    /// The message the last FFI call left behind, which the caller reads before the next call.
    fn last_error() -> String {
        ffi_helpers::error_handling::take_last_error()
            .expect("a failed check records a last error")
            .to_string()
    }

    /// The check answers 0 for a transaction that can be valid in the next block, 1 for one built
    /// for another branch, 2 for an expired one, and -1 when it cannot judge, which is a refusal
    /// to submit as well.
    #[test]
    fn check_transaction_submittable_codes() {
        let fixture = SubmissionFixture::mainnet(3_543_000);
        let old_branch = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);

        // The server is on the last block under NU6.3, so the next block is the one before NU7.
        assert_eq!(fixture.check(&old_branch, 3_543_403), 0);
        // One block later the next block is the activation block, which only NU7 transactions fit.
        assert_eq!(fixture.check(&old_branch, 3_543_404), 1);

        // It can still be mined in the block at its expiry height, and no longer after it.
        let expiring = empty_v6_transaction(BranchId::Nu7, 3_600_000);
        assert_eq!(fixture.check(&expiring, 3_599_999), 0);
        assert_eq!(fixture.check(&expiring, 3_600_000), 2);

        // A height that is not one fails closed, and says why.
        assert_eq!(fixture.check(&old_branch, -1), -1);
        assert!(
            last_error().contains("the submission server's height is unknown"),
            "an unknown server height is reported as such"
        );

        // Bytes that are no transaction cannot be judged.
        assert_eq!(fixture.check(&[0u8; 3], 3_543_403), -1);
        assert!(!last_error().is_empty());
    }

    /// The wallet may be ahead of the server it submits to, and the block a transaction is mined in
    /// is never earlier than the wallet's tip.
    #[test]
    fn check_transaction_submittable_uses_the_wallet_tip_when_it_is_higher() {
        let fixture = SubmissionFixture::mainnet(3_543_000);
        let old_branch = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);
        assert_eq!(
            fixture.check(&old_branch, 3_543_000),
            0,
            "both stand on a block under NU6.3"
        );

        fixture.set_tip(3_543_404);

        assert_eq!(
            fixture.check(&old_branch, 3_543_000),
            1,
            "the wallet's tip makes the next block the activation block, the server's height does not"
        );
    }

    /// A wallet that has not synced yet has no tip, and then the server's height is all there is to
    /// judge by.
    #[test]
    fn check_transaction_submittable_uses_the_server_height_alone_without_a_wallet_tip() {
        let fixture = SubmissionFixture::new(NETWORK_ID_MAINNET, None);
        let old_branch = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);

        assert_eq!(fixture.check(&old_branch, 3_543_403), 0);
        assert_eq!(fixture.check(&old_branch, 3_543_404), 1);
    }

    /// The activation height is the network's own, not mainnet's.
    #[test]
    fn check_transaction_submittable_uses_the_networks_own_activation_height() {
        let fixture = SubmissionFixture::new(NETWORK_ID_TESTNET, Some(4_465_000));
        let old_branch = empty_v6_transaction(BranchId::Nu6_3, 4_500_000);
        let new_branch = empty_v6_transaction(BranchId::Nu7, 4_500_000);

        // Testnet activates NU7 at 4,465,026.
        assert_eq!(fixture.check(&old_branch, 4_465_024), 0);
        assert_eq!(fixture.check(&new_branch, 4_465_024), 1);
        assert_eq!(fixture.check(&old_branch, 4_465_025), 1);
        assert_eq!(fixture.check(&new_branch, 4_465_025), 0);
    }

    /// Only a v5 or later encoding commits to its consensus branch, so only its branch can be
    /// compared. Before v5 the encoding has none to compare, and just the expiry is judged.
    #[test]
    fn check_transaction_submittable_compares_the_branch_only_for_v5_and_later() {
        let fixture = SubmissionFixture::mainnet(3_543_000);
        // The next block is the activation block.
        let server = 3_543_404;

        for version in [TxVersion::V5, TxVersion::V6] {
            let old_branch = empty_transaction(version, BranchId::Nu6_3, 3_600_000);
            assert_eq!(fixture.check(&old_branch, server), 1, "{version:?}");
        }

        let v4 = empty_transaction(TxVersion::V4, BranchId::Nu6_3, 3_600_000);
        assert_eq!(fixture.check(&v4, server), 0, "v4 commits to no branch");
        let expired_v4 = empty_transaction(TxVersion::V4, BranchId::Nu6_3, 3_543_000);
        assert_eq!(fixture.check(&expired_v4, server), 2, "v4 still expires");
    }

    /// An expiry height of 0 is no expiry at all, and a transaction that is wrong on both counts is
    /// reported for its branch. The block after 3,700,000 is under NU8, which mainnet activates at
    /// 3,685,000, so the transaction that never expires is built for NU8.
    #[test]
    fn check_transaction_submittable_treats_expiry_zero_as_none_and_reports_the_branch_first() {
        let fixture = SubmissionFixture::mainnet(3_543_000);

        let never_expires = empty_v6_transaction(BranchId::Nu8, 0);
        assert_eq!(fixture.check(&never_expires, 3_700_000), 0);

        // Wrong on both counts: built for the old branch, and expired by the next block.
        let both = empty_v6_transaction(BranchId::Nu6_3, 3_543_000);
        assert_eq!(fixture.check(&both, 3_543_404), 1);
    }

    /// The wire encoding of a v7 transaction built for `branch` and expiring at `expiry`, which
    /// spends one transparent coin the wallet does not know and pays most of it to one transparent
    /// output. Unlike an empty transaction, its body reaches past byte 19.
    fn v7_payment(branch: BranchId, expiry: u32) -> Vec<u8> {
        let coin_value = Zatoshis::const_from_u64(100_000_000);
        let paid = Zatoshis::const_from_u64(99_990_000);
        let bundle = transparent::bundle::Bundle::<transparent::bundle::Authorized, Zatoshis>::from_legacy_parts(
            vec![transparent::bundle::TxIn::from_parts(
                OutPoint::new([3; 32], 0),
                transparent::address::Script(zcash_script::script::Code(vec![])),
                u32::MAX,
            )],
            vec![TxOut::new(
                paid,
                TransparentAddress::PublicKeyHash([7; 20]).script().into(),
            )],
            transparent::bundle::Authorized,
        );
        let transparent_balance = (coin_value - paid).expect("the coin covers the payment");
        let data = zcash_primitives::transaction::TransactionData::<
            zcash_primitives::transaction::Authorized,
        >::from_parts_v7_balanced(
            branch,
            0,
            BlockHeight::from_u32(expiry),
            ZatBalance::from(transparent_balance),
            |_| Some(coin_value),
            Zatoshis::ZERO,
            Some(bundle),
            None,
            None,
            None,
        )
        .expect("the payment balances");
        let mut raw = Vec::new();
        data.freeze()
            .expect("the payment freezes")
            .write(&mut raw)
            .expect("the payment serializes");
        raw
    }

    /// The 32-bit little-endian word at `offset` of a raw transaction.
    fn word_at(raw: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(raw[offset..offset + 4].try_into().expect("four bytes"))
    }

    /// A v7 transaction (ZIP 248) is judged by the expiry it carries. Its header has no lock time,
    /// so the expiry is at byte 12, where v5 and v6 keep the lock time, and bytes 16 to 19, where v5
    /// and v6 keep the expiry, already belong to its body. A check that reads the expiry at the v6
    /// offset takes body bytes for it, and refused valid v7 sends as expired in the Android SDK.
    /// Testnet activates NU8, whose transactions are v7, at 4,726,000; the heights are those of one
    /// of the refused sends, which expired at 4,756,326.
    #[test]
    fn check_transaction_submittable_reads_the_expiry_of_a_v7_transaction() {
        let fixture = SubmissionFixture::new(NETWORK_ID_TESTNET, Some(4_756_200));
        let expiry = 4_756_326;
        let raw = v7_payment(BranchId::Nu8, expiry);

        assert_eq!(word_at(&raw, 12), expiry, "v7 keeps its expiry at byte 12");
        let v6 = empty_v6_transaction(BranchId::Nu8, expiry);
        assert_eq!(word_at(&v6, 16), expiry, "v6 keeps its expiry at byte 16");
        // Only the expiry at byte 12 passes the three checks below, which pin both sides of it.
        assert_ne!(
            word_at(&raw, 16),
            expiry,
            "bytes 16 to 19 of a v7 transaction are not its expiry"
        );

        assert_eq!(fixture.check(&raw, 4_756_200), 0);
        // It can still be mined in the block at its expiry height, and no longer after it.
        assert_eq!(fixture.check(&raw, 4_756_325), 0);
        assert_eq!(fixture.check(&raw, 4_756_326), 2);
    }

    /// The branch a v7 transaction carries is compared like that of any other v5 or later
    /// encoding: one built for NU8 fits no block before NU8's activation, which mainnet has at
    /// 3,685,000.
    #[test]
    fn check_transaction_submittable_compares_the_branch_of_a_v7_transaction() {
        let fixture = SubmissionFixture::mainnet(3_684_000);
        let raw = empty_transaction(TxVersion::V7, BranchId::Nu8, 3_690_000);

        // The next block is the last one under NU7.
        assert_eq!(fixture.check(&raw, 3_684_998), 1);
        // The next block is the activation block.
        assert_eq!(fixture.check(&raw, 3_684_999), 0);
    }

    /// A valid transaction remains submittable through the final preactivation block.
    #[test]
    fn check_transaction_submittable_accepts_valid_work_until_activation() {
        let fixture = SubmissionFixture::mainnet(3_543_000);
        let old_branch = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);

        // Both next blocks are still under the transaction's NU6.3 branch.
        assert_eq!(fixture.check(&old_branch, 3_543_356), 0);
        assert_eq!(fixture.check(&old_branch, 3_543_403), 0);
    }

    /// Everything the check cannot judge fails closed: -1, with the reason left for the caller, and
    /// nothing created on the way.
    #[test]
    fn check_transaction_submittable_fails_closed_when_it_cannot_judge() {
        let fixture = SubmissionFixture::mainnet(3_543_000);
        let raw = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);
        assert_eq!(
            fixture.check(&raw, 3_543_403),
            0,
            "the control is submittable"
        );

        // A server height that is no block height is unknown, whatever the C caller passes.
        for height in [i64::MIN, -1, i64::from(u32::MAX) + 1, i64::MAX] {
            assert_eq!(fixture.check(&raw, height), -1, "server height {height}");
            assert!(last_error().contains("unknown"), "server height {height}");
        }
        // The highest block height there can be is followed by no block.
        assert_eq!(fixture.check(&raw, i64::from(u32::MAX)), -1);
        assert!(last_error().contains("no block can follow"));

        // A network that does not exist.
        assert_eq!(
            check_submittable_at(fixture.path_bytes(), 99, &raw, 3_543_403),
            -1
        );
        assert!(last_error().contains("Invalid network type"));

        // No transaction at all, with the null pointer a caller with an empty buffer may pass.
        assert_eq!(
            unsafe {
                zcashlc_check_transaction_submittable(
                    fixture.path_bytes().as_ptr(),
                    fixture.path_bytes().len(),
                    fixture.network_id,
                    std::ptr::null(),
                    0,
                    3_543_403,
                )
            },
            -1
        );
        assert!(!last_error().is_empty());

        // A transaction that is cut short.
        assert_eq!(fixture.check(&raw[..raw.len() - 1], 3_543_403), -1);
        assert!(!last_error().is_empty());
    }

    /// The check opens the wallet to read its tip and must neither create a wallet database where
    /// there is none nor name its path in the error.
    #[test]
    fn check_transaction_submittable_without_a_wallet_database_creates_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("missing.sqlite");
        let raw = empty_v6_transaction(BranchId::Nu6_3, 3_594_240);

        let result = check_submittable_at(
            path.to_str().unwrap().as_bytes(),
            NETWORK_ID_MAINNET,
            &raw,
            3_543_403,
        );

        assert_eq!(result, -1);
        let error = last_error();
        assert!(
            !error.contains(path.to_str().unwrap()),
            "the error must not leak the database path: {error}"
        );
        assert!(!path.exists(), "the check must not create the database");
    }

    /// Decrypt-and-store reads a transaction under the branch of the block after the one it was
    /// mined in, so a transaction built for NU8 has to parse from the first NU8 block on.
    #[test]
    fn a_v6_transaction_on_the_nu8_branch_parses() {
        use zcash_protocol::consensus::MAIN_NETWORK;

        let raw = empty_v6_transaction(BranchId::Nu8, 3_685_100);
        let next = BlockHeight::from_u32(3_685_101);

        let tx = Transaction::read(&raw[..], BranchId::for_height(&MAIN_NETWORK, next))
            .expect("a transaction on the NU8 branch parses");

        assert_eq!(tx.consensus_branch_id(), BranchId::Nu8);
    }
}

// ── Slipstream FFI surface ────────────────────────────────────────────────────
//
// These functions are ADDITIVE — they do not modify any existing item above.
// Pattern mirrors `zcashlc_create_tor_runtime` / `zcashlc_free_tor_runtime`
// (lib.rs:3157-3195): Box::into_raw / Box::from_raw, catch_panic, unwrap_exc_or_null.
// D7 deviation: the tokio runtime is created at `open` and lives for the full
// handle lifetime (dropped at `free`), not created per-start. This mirrors the
// TorRuntime precedent where the runtime is owned by the handle.
//
// cbindgen note (C4/C12): cbindgen only parses the root crate. `FfiSlipstreamSnapshot`
// and `FfiSlipstreamEvent` are therefore defined directly here so they appear in the
// generated `zcashlc.h`.
//
// `SlipstreamHandle` MUST also be defined here (not imported from the dep crate) so
// cbindgen emits `typedef struct SlipstreamHandle SlipstreamHandle;` in the header.
// Without it the ObjC module fails to compile with "unknown type name 'SlipstreamHandle'".
// This is the TorRuntime pattern: `TorRuntime` is defined in rust/src/tor.rs (crate-local)
// so cbindgen can see and emit its opaque typedef. We wrap the core handle in a thin
// crate-local newtype here — the wrapper owns the core handle via `inner`.

use slipstream_core::ffi_handle::SyncState;

/// One-shot startup capability, independent of the exclusively borrowed Slipstream handle.
/// Retain until start returns; cancel/snapshot may race start and each other. Free is exclusive.
pub struct FfiSlipstreamTorStartupV1 {
    control: slipstream_core::TorStartupControl,
    claimed: std::sync::atomic::AtomicBool,
    terminal_status: std::sync::Mutex<Option<u32>>,
}

/// Retained startup status for one immutable generation. Status values match ZCASHLC_TOR_STARTUP_*.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FfiSlipstreamTorStartupSnapshotV1 {
    pub generation: u64,
    pub status: u32,
}

impl FfiSlipstreamTorStartupV1 {
    fn observe_terminal(&self, terminal: &mut Option<u32>) -> u32 {
        use slipstream_core::TorStartupPhase;
        if let Some(status) = *terminal {
            return status;
        }
        let mut snapshot = self.control.snapshot();
        let expired = tokio::time::Instant::now() >= self.control.deadline();
        if snapshot.phase == TorStartupPhase::Starting && expired {
            // A native completion before the deadline takes precedence over an older read.
            snapshot = self.control.snapshot();
        }
        let status = match snapshot.phase {
            TorStartupPhase::Starting if expired => ZCASHLC_TOR_STARTUP_TIMED_OUT,
            TorStartupPhase::Starting => ZCASHLC_TOR_STARTUP_PENDING,
            TorStartupPhase::Ready => ZCASHLC_TOR_STARTUP_READY,
            TorStartupPhase::Failed => ZCASHLC_TOR_STARTUP_FAILED,
            TorStartupPhase::TimedOut => ZCASHLC_TOR_STARTUP_TIMED_OUT,
            TorStartupPhase::Cancelled => ZCASHLC_TOR_STARTUP_CANCELLED,
        };
        if status != ZCASHLC_TOR_STARTUP_PENDING {
            *terminal = Some(status);
        }
        status
    }

    fn snapshot(&self) -> FfiSlipstreamTorStartupSnapshotV1 {
        let mut terminal = self
            .terminal_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        FfiSlipstreamTorStartupSnapshotV1 {
            generation: self.control.snapshot().generation,
            status: self.observe_terminal(&mut terminal),
        }
    }

    fn claim(&self) -> bool {
        self.claimed
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    fn fail_admission(&self) {
        // Commit includes the decision: cancellation cannot publish between the read and write.
        #[cfg(test)]
        tor_startup_ffi_tests::before_admission_commit();
        let mut terminal = self
            .terminal_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if self.observe_terminal(&mut terminal) == ZCASHLC_TOR_STARTUP_PENDING {
            *terminal = Some(ZCASHLC_TOR_STARTUP_FAILED);
        }
    }
}

/// Establishes a monotonic deadline before admission. Null indicates an unrepresentable budget.
/// Free the returned capability with zcashlc_slipstream_tor_startup_free_v1.
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_slipstream_tor_startup_begin_v1(
    generation: u64,
    remaining_ms: u64,
) -> *mut FfiSlipstreamTorStartupV1 {
    let now = tokio::time::Instant::now();
    let Some(deadline) = now.checked_add(std::time::Duration::from_millis(remaining_ms)) else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(FfiSlipstreamTorStartupV1 {
        control: slipstream_core::TorStartupControl::new(generation, deadline),
        claimed: std::sync::atomic::AtomicBool::new(false),
        terminal_status: std::sync::Mutex::new(None),
    }))
}

/// Immediately wakes native bootstrap/admission. A Ready session still requires ordinary stop.
/// # Safety
/// Capability must be null or live. May race snapshot/start/cancel; never free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_tor_startup_cancel_v1(
    startup: *const FfiSlipstreamTorStartupV1,
) {
    if let Some(startup) = unsafe { startup.as_ref() } {
        let mut terminal = startup
            .terminal_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match startup.observe_terminal(&mut terminal) {
            ZCASHLC_TOR_STARTUP_PENDING => {
                startup.control.cancel();
                startup.observe_terminal(&mut terminal);
            }
            ZCASHLC_TOR_STARTUP_TIMED_OUT => {
                // Wake unfinished native work without reclassifying an exposed timeout.
                startup.control.cancel();
            }
            _ => {}
        }
    }
}

/// Read retained status without touching the exclusively borrowed engine handle.
/// # Safety
/// Capability must be null or live. May race snapshot/start/cancel; never free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_tor_startup_snapshot_v1(
    startup: *const FfiSlipstreamTorStartupV1,
) -> FfiSlipstreamTorStartupSnapshotV1 {
    unsafe { startup.as_ref() }.map_or(
        FfiSlipstreamTorStartupSnapshotV1 {
            generation: 0,
            status: ZCASHLC_TOR_STARTUP_INVALID,
        },
        FfiSlipstreamTorStartupV1::snapshot,
    )
}

/// Releases caller ownership. The engine keeps its clone until replaced/freed; this does not stop it.
/// # Safety
/// Capability must be null or live; no other capability call or start may use it during/after free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_tor_startup_free_v1(
    startup: *mut FfiSlipstreamTorStartupV1,
) {
    if !startup.is_null() {
        drop(unsafe { Box::from_raw(startup) });
    }
}

/// Opt-in bounded Tor start. The capability supplies generation and deadline; each is one-shot.
/// Like [`zcashlc_slipstream_start`], it reads the installed OHTTP configuration: a gateway endpoint rides
/// OHTTP only when one is installed for the wallet's network, otherwise it is a plain server.
/// Returns false for reused/stale/cancelled/expired capabilities without disturbing the active pass.
/// Retained capability status reports startup, independently of legacy progress/error snapshots.
/// # Safety
/// Same handle/directory/UFVK rules as zcashlc_slipstream_start. Capability must be live through
/// this call; only capability cancel/snapshot may run concurrently. Handle calls remain exclusive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_start_v2(
    handle: *mut SlipstreamHandle,
    ufvk: *const u8,
    ufvk_len: usize,
    birthday_height: u64,
    tor_dir: *const u8,
    tor_dir_len: usize,
    startup: *const FfiSlipstreamTorStartupV1,
) -> bool {
    let Some(startup) = (unsafe { startup.as_ref() }) else {
        return false;
    };
    if !startup.claim() {
        return false;
    }
    unsafe {
        start_slipstream(
            handle,
            ufvk,
            ufvk_len,
            birthday_height,
            tor_dir,
            tor_dir_len,
            Some(startup),
        )
    }
}

/// Opaque handle to a Slipstream engine instance.
///
/// Wraps [`slipstream_core::ffi_handle::SlipstreamHandle`] as a crate-local newtype so
/// that cbindgen (which only parses the root crate) emits the required opaque typedef
/// `typedef struct SlipstreamHandle SlipstreamHandle;` in the generated `zcashlc.h`.
///
/// All state is stored in `inner`; the six `zcashlc_slipstream_*` functions delegate
/// directly to it.
pub struct SlipstreamHandle {
    tor_startup: Option<slipstream_core::TorStartupControl>,
    tor_startup_generation: Option<u64>,
    inner: slipstream_core::ffi_handle::SlipstreamHandle,
    /// [API v2.1 E-1] Upstream-summary cache: the expensive `get_wallet_summary` walk is
    /// rationed HERE (engine-side), so hosts may call the unified summary whenever they
    /// like. Arc'd because the background refresh thread outlives the FFI call.
    summary_cache: std::sync::Arc<std::sync::Mutex<Option<SummaryCacheEntry>>>,
    /// [API v2.1 E-1] One background refresh in flight at a time.
    summary_refresh_inflight: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// [#1806] Last successfully-read recovery-balance nets (account-uuid bytes → reconciled
    /// net zatoshi), used ONLY as a fallback when the bounded (250 ms) read of
    /// `ext_slipstream_v_recovery_balance` is contended — so a momentarily-locked view never
    /// nulls the whole summary. `None` until the first successful read; see
    /// [`zcashlc_slipstream_wallet_summary`].
    recovery_nets_cache: std::sync::Mutex<Option<std::collections::HashMap<[u8; 16], i64>>>,
    /// [API v2.1 E-2] Tip-freshness for the [#1591] stale-tip spendable mask — the engine
    /// owns the FACT (it is the thing refreshing the tip); hosts apply the mask transform.
    /// `shouldMarkChainTipUpdated` semantics at the source: fresh once THIS run has
    /// persisted a freshly-fetched server tip (`Progress::tip_refreshes` advanced past the
    /// baseline captured at `start()` — the engine bumps it only after `update_chain_tip`
    /// succeeds), or when a pass reaches Done. Counter-based (not tip-value-based) so the
    /// E-3 DB-seeded tip can neither fake freshness nor suppress a genuine refresh that
    /// happens to fetch the same height.
    tip_refreshes_at_run_start: std::sync::atomic::AtomicU64,
    tip_fresh: std::sync::atomic::AtomicBool,
    /// [API v2.1 E-2] `stop()` timestamp: freshness survives a stop→start hop shorter than
    /// [`tip_fresh_stop_window`] (quick-background parity with the SDK's `SDKFlags.sdkStarted()`
    /// before NU7, which keeps a flat 120 s window).
    last_stop_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// [v0.7 P1b] Alternate lightwalletd servers for probe-then-commit + wire
    /// failover. Set via [`zcashlc_slipstream_set_alternate_servers`]; each
    /// `start()` merges them into the pass config, deduped against the
    /// handle's primary (hosts pass their FULL server list — the selected
    /// server is usually in it). Empty = pre-v0.7 single-server behavior.
    alternate_servers: std::sync::Mutex<Vec<slipstream_core::config::Endpoint>>,
    /// [#1806] Post-restore balance-hold state (latch + last-observed recovery flag + last real
    /// heights). See [`PostFlipHold`] and [`zcashlc_slipstream_wallet_summary`].
    post_flip_hold: std::sync::Mutex<PostFlipHold>,
}

/// [API v2.1 E-1] One cached upstream wallet summary + the engine facts it was captured
/// under. Refresh triggers: the pass crossed a range boundary (`ranges_completed` moved),
/// the engine state changed (e.g. Syncing → Done), or — outside a scan — the idle TTL
/// elapsed. While Syncing between boundaries the cache is served as-is: this is the T5.5
/// no-walk-while-scanning invariant, now engine-owned.
struct SummaryCacheEntry {
    captured_at: std::time::Instant,
    ranges_completed: u64,
    state: u8,
    /// [#1806] `None` = a walked "no balance data yet" result, cached like any other so a
    /// fresh / just-imported wallet does not re-walk synchronously on every poll tick.
    summary: Option<WalletSummary<AccountUuid>>,
    /// [#1806] The `is_recovering` flag captured when THIS entry's walk STARTED. A `Some`
    /// walked while recovering predates the `is_recovering 1→0` flip, so it is a STALE pre-flip
    /// summary (see [`classify_upstream`] / C1): the post-restore hold must not release on it or
    /// serve it raw. `false` for a walk that ran outside recovery (post-flip → fresh).
    walked_while_recovering: bool,
}

/// [API v2.1 E-1] Idle refresh TTL — matches the SDK's historical idle/error refetch cadence.
const SUMMARY_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(2);
/// [API v2.1 E-2] The stop→start hop tip freshness survives while the handle knows no tip yet:
/// 1.6 blocks at the 75-second spacing that holds from Blossom until NU7, which is also the flat
/// window the legacy synchronizer's `SDKFlags.sdkStarted()` keeps.
const TIP_FRESH_STOP_WINDOW_WITHOUT_TIP: std::time::Duration = std::time::Duration::from_secs(120);

/// The stop→start hop tip freshness survives: 1.6 target block intervals of the block after
/// `known_tip`, the last tip this handle knows (`Progress::chain_tip`, seeded from the wallet
/// database at open). That is 120 s at 75-second blocks and 40 s at NU7's 25 seconds. A
/// `known_tip` of `0` (no tip is known) or above `u32::MAX` (not a block height) takes
/// [`TIP_FRESH_STOP_WINDOW_WITHOUT_TIP`] instead.
fn tip_fresh_stop_window<P: Parameters>(network: &P, known_tip: u64) -> std::time::Duration {
    match u32::try_from(known_tip) {
        Ok(tip) if tip > 0 => {
            let spacing =
                block_spacing::pow_target_spacing(network, BlockHeight::from_u32(tip) + 1);
            std::time::Duration::from_millis(u64::from(spacing) * 1_600)
        }
        _ => TIP_FRESH_STOP_WINDOW_WITHOUT_TIP,
    }
}

/// [MOB-1850] The budget the engine gives each of the two bounded waits a stop or start makes:
/// one for the aborted passes, one for its wallet commit. Far above the worst observed device
/// commit (a few seconds, A10).
const SLIPSTREAM_STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// The stack each thread of a handle's runtime gets in an unoptimized build.
///
/// A session's first poll runs on one of those threads, from the task down to its first network
/// dial, without yielding. Unoptimized, the session's async frames give every nested future a
/// stack slot of its own, and that one poll needs about 2.1 MiB: past the 2 MiB a thread gets by
/// default, on which a debug build aborts with a stack overflow whenever a session gets as far as
/// dialling its server. An optimized build needs a few hundred KiB on the same path and keeps the
/// default, because every thread of the runtime, the blocking pool's included, reserves this much.
#[cfg(debug_assertions)]
const UNOPTIMIZED_SLIPSTREAM_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;

/// C-compatible snapshot of Slipstream engine progress. Returned by
/// [`zcashlc_slipstream_snapshot`] (by value — no heap allocation).
///
/// Sync state codes: 0 = idle, 1 = syncing, 2 = error, 3 = done.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct FfiSlipstreamSnapshot {
    /// Current chain tip height as reported by the server (0 = not yet fetched).
    pub chain_tip: u64,
    /// Number of compact blocks fetched in the current/last sync pass.
    pub fetched_blocks: u64,
    /// Number of compact blocks scanned in the current/last sync pass.
    pub scanned_blocks: u64,
    /// Number of transactions enhanced in the current/last sync pass.
    pub enhanced_txs: u64,
    /// End height of the block range currently being processed.
    pub current_range_end: u64,
    /// Sync state: 0 = idle, 1 = syncing, 2 = error, 3 = done.
    pub state: u8,
    // ── T5.5 counter-based progress fields (appended at END for padding stability) ──
    /// Total blocks in the current pass. Set (not accumulated) by the scheduler each time
    /// suggest_scan_ranges returns: value = scanned_so_far + sum(all returned ranges).
    /// Denominator for counter-based progress: scanned_blocks / pass_total_blocks.
    pub pass_total_blocks: u64,
    /// Spendable hint: 0 = not yet spendable; 1 = a ChainTip-priority range has completed
    /// scanning (≈ SBS funds-spendable semantics). Latches to 1; never resets within a pass.
    pub spendable_hint: u8,
    // ── T5.6 range-boundary signals (appended at END for padding stability) ──
    /// Number of suggested ranges whose scan+enhancement has completed in the current pass.
    /// Swift observes this counter and triggers ONE balance-summary fetch per boundary.
    pub ranges_completed: u64,
    // ── API v2 fields (appended at END for padding stability) ──
    /// 1 while the wallet is inside its recovery (restore backfill) window; engine-computed
    /// with the fail-safe latch built in (terminal Done/Error force 0).
    pub is_recovering: u8,
    /// Blessed progress, 0..=1000. During a catch-up of more than 100 blocks (queued scan work
    /// while the wallet is not recovering) it is the catch-up's own progress: it starts at 0
    /// and climbs to 1000. It never regresses within the catch-up while the engine handle
    /// lives, across stop and start. A new handle, or a resume after a stop during which more
    /// than 100 new blocks arrived, starts again from 0 for the work that is left.
    /// Otherwise it is the session floor, as before. Done forces 1000. Replaces host-side
    /// progress math.
    pub progress_permille: u16,
    /// Seconds since last forward progress while syncing; 0 otherwise.
    pub stalled_seconds: u32,
    // ── API v2.1 fields (appended at END for padding stability) ──
    /// [E-2] 1 once the CURRENT run has refreshed the wallet-DB chain tip (the [#1591]
    /// stale-tip fact, engine-owned) AND has since completed a ChainTip-priority scan range
    /// (`spendable_hint` = 1), or once a pass reached Done. The tip-refresh counter advancing
    /// past its `start()` baseline (bumped only after `update_chain_tip` succeeds) proves the
    /// tip moved; the completed range proves the wallet database can vouch for the spendable
    /// value at that tip — between the two it reports every non-stabilized note as unspendable.
    /// Survives stop→start hops shorter than 1.6 target block intervals of the block after the
    /// last known tip (120 s before NU7, 40 s from it). While 0, hosts must mask spendable
    /// balances (the mask transform stays host-side because the C `AccountBalance` cannot
    /// express the awaiting-resolution shift).
    pub tip_fresh: u8,
    /// [E-4] Monotonic version of the wallet's stored transaction set: bumps exactly when
    /// enhancement stores/updates a tx, the mempool monitor stores a 0-conf hit, a stored tx is
    /// mined or un-mined (a reorg or truncate), a range boundary detects a reconcile-linkage
    /// transition, or the host pokes [`zcashlc_slipstream_notify_tx_change`] after a submit. A tx
    /// that expires unmined bumps nothing. Host rule (one line): version moved since the last
    /// poll → re-fetch transactions + publish `foundTransactions`. Never reset while the handle
    /// lives.
    pub tx_set_version: u64,
}

/// [MOB-1850] C-compatible stop report: what a Slipstream stop found. Returned by
/// [`zcashlc_slipstream_stop`] and [`zcashlc_slipstream_stop_for_wallet_change`] (by value — no
/// heap allocation).
///
/// The engine's own `FfiSlipstreamStopReport`, re-declared here because cbindgen reads only this
/// crate, as the snapshot is. It is converted from the engine's C form, so the conversion stays
/// the engine's. The fields keep the engine's order: `repr(C)` lays them out in declaration order,
/// and the engine documents that layout for every C wrapper.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FfiSlipstreamStopReport {
    /// 1 when every pass the engine had aborted finished unwinding within the budget, 0 otherwise.
    pub settled: u8,
    /// 1 when no engine wallet writer was still running within the budget, 0 otherwise. The wallet
    /// file was proved quiescent only when this and `settled` are both 1.
    pub drained: u8,
    /// How long the wait for the aborted passes took, in whole milliseconds.
    pub settle_ms: u64,
    /// How long the wait for the engine's wallet writers took, in whole milliseconds.
    pub drain_ms: u64,
}

impl From<slipstream_core::ffi_handle::StopReport> for FfiSlipstreamStopReport {
    fn from(report: slipstream_core::ffi_handle::StopReport) -> Self {
        let engine = slipstream_core::ffi_handle::FfiSlipstreamStopReport::from(report);
        Self {
            settled: engine.settled,
            drained: engine.drained,
            settle_ms: engine.settle_ms,
            drain_ms: engine.drain_ms,
        }
    }
}

/// [API v2.1 E-6] C-compatible wallet-provisioning anchor. Returned by
/// [`zcashlc_slipstream_restore_anchor`]; free with
/// [`zcashlc_slipstream_free_restore_anchor`].
///
/// RESTORE intent: `height` = the recover_until height (always valid by policy — live tip
/// or the offline `max(checkpoint, birthday+1)` fallback); `treestate` null.
/// NEW intent: `height` + serialized `TreeState` protobuf bytes = the reorg-safe recent
/// tree state; `height` 0 + null `treestate` when offline (host keeps its checkpoint).
#[repr(C)]
pub struct FfiRestoreAnchor {
    /// See the type docs — recover_until (restore) or the anchor height (new).
    pub height: u64,
    /// Serialized `TreeState` protobuf bytes, or null (see the type docs).
    pub treestate: *mut u8,
    /// Length of `treestate` (0 when null).
    pub treestate_len: usize,
}

/// C-compatible Slipstream engine event record. Returned by
/// [`zcashlc_slipstream_drain_events`] in a caller-allocated buffer.
///
/// Event tags: 1 = SyncStarted, 2 = SyncProgress, 3 = SyncDone,
/// 4 = SyncError, 5 = FoundTransactions.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FfiSlipstreamEvent {
    /// Event tag (see type documentation for values).
    pub tag: u8,
    /// For SyncDone: transactions stored. For SyncError: error code. Others: 0.
    pub value: u64,
}

/// Installs (once per process) a chaining panic hook that reports every Rust panic
/// through `tracing::error!` before delegating to the previously-installed hook.
///
/// `zcashlc_init_on_load` installs `log_panics`,
/// which reports panics via the `log` facade — that reaches os_log only through the
/// `tracing-log` bridge AND only when the app initialized logging at a level that
/// admits it. This hook reports directly through `tracing` so device logs always
/// carry the panic message and backtrace location, no matter how the `log` facade
/// is configured. Chaining preserves `log_panics` (and any test-harness hook).
static SLIPSTREAM_PANIC_HOOK: std::sync::Once = std::sync::Once::new();

fn install_slipstream_panic_hook() {
    SLIPSTREAM_PANIC_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            tracing::error!(panic = %info, "rust panic");
            previous(info);
        }));
    });
}

/// Opens a Slipstream engine handle.
///
/// - `db_data`/`db_data_len`: path to the wallet data.db (UTF-8 bytes, no NUL terminator).
/// - `server_host`/`server_host_len`: lightwalletd hostname (UTF-8 bytes). When it is the
///   gateway of a network in the installed OHTTP configuration (`zcashlc_ohttp_configure`),
///   each [`zcashlc_slipstream_start`] reaches it through OHTTP.
/// - `server_port`: lightwalletd port.
/// - `use_tls`: `true` for TLS (mainnet), `false` for plaintext.
/// - `network_id`: `1` for mainnet, `0` for testnet.
/// - `total_memory_bytes`: host physical memory in bytes (Swift passes
///   `ProcessInfo.processInfo.physicalMemory`); `0` = unknown. Drives device-memory
///   budget derating at start for <3 GiB devices (T8.4); `0`/big devices keep defaults.
///
/// Returns an opaque handle pointer, or null on failure.
/// Free with [`zcashlc_slipstream_free`] when done.
///
/// # Safety
///
/// - `db_data` must be non-null and valid for reads for `db_data_len` bytes, with
///   alignment of `1`. Its contents must be a valid system path in the OS's preferred
///   representation.
/// - `server_host` must be non-null and valid for reads for `server_host_len` bytes,
///   with alignment of `1`. Its contents must be valid UTF-8.
/// - Neither pointer's memory must be mutated for the duration of the call.
/// - `db_data_len` and `server_host_len` must each be no larger than `isize::MAX`.
/// - Call [`zcashlc_slipstream_free`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_open(
    db_data: *const u8,
    db_data_len: usize,
    server_host: *const u8,
    server_host_len: usize,
    server_port: u16,
    use_tls: bool,
    network_id: u32,
    total_memory_bytes: u64,
) -> *mut SlipstreamHandle {
    let res = catch_panic(|| {
        // B1 : make sure every panic is visible in device logs (os_log via
        // the tracing layers) — see install_slipstream_panic_hook.
        install_slipstream_panic_hook();

        let db_path = Path::new(OsStr::from_bytes(unsafe {
            slice::from_raw_parts(db_data, db_data_len)
        }));
        let host =
            std::str::from_utf8(unsafe { slice::from_raw_parts(server_host, server_host_len) })
                .map_err(|e| anyhow!("server_host UTF-8: {e}"))?;
        let network = if network_id == 1 {
            MainNetwork
        } else {
            TestNetwork
        };

        // [B6, second half] Backfill the anchor-retention marks of a database an older engine
        // wrote, whose flush never persisted the marks its in-memory trees drew: the open-time
        // deep-history heal spares only ids present in the SQLITE store's retained set, so
        // reconcile the marks BEFORE any engine session (and with it the heal) exists —
        // including the E-3 snapshot seed's own `WalletSession::open` a few lines below, which
        // already runs that heal on every open. Non-fatal by design — a wallet that cannot be
        // marked must still open and sync.
        let network_params = NetworkParams::Standard(network);
        match unsafe { wallet_db(system_rng(), db_data, db_data_len, network_params) }.and_then(
            |mut wallet| {
                retained_marks::reconcile_retained_anchor_marks(&mut wallet, &network_params)
            },
        ) {
            Ok(0) => {}
            Ok(n) => {
                tracing::info!(
                    marks = n,
                    "retained anchor marks reconciled into the wallet store"
                )
            }
            Err(e) => {
                tracing::warn!(%e, "retained anchor-mark reconcile failed (non-fatal) — continuing")
            }
        }

        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        runtime.worker_threads(4).enable_all();
        #[cfg(debug_assertions)]
        runtime.thread_stack_size(UNOPTIMIZED_SLIPSTREAM_THREAD_STACK_SIZE);
        let runtime = runtime.build().map_err(|e| anyhow!("tokio runtime: {e}"))?;

        let inner = slipstream_core::ffi_handle::SlipstreamHandle {
            runtime,
            progress: std::sync::Arc::new(slipstream_core::events::Progress::default()),
            state: std::sync::Arc::new(std::sync::Mutex::new(SyncState::Idle)),
            events: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            task: None,
            unfinished_passes: Vec::new(),
            pass_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            endpoint: slipstream_core::config::Endpoint {
                host: host.to_string(),
                port: server_port,
                tls: use_tls,
            },
            wallet_db_path: db_path.to_path_buf(),
            network,
            total_memory_bytes,
        };

        // [API v2.1 E-3] Truthful-from-open snapshot: seed the progress atomics from the
        // persisted wallet DB (the same inputs the first suggest round would use), so a
        // pre-pass snapshot never lies — `is_recovering` is correct on a mid-restore
        // relaunch, the permille floor holds a 99%-synced wallet's real position (a wallet
        // opened more than 100 blocks behind and not recovering reads its catch-up run's 0
        // instead), and `chain_tip` reports the last persisted tip. Hosts must NOT compensate.
        // Failures degrade to the zero snapshot (truthful for a fresh wallet) — the seed
        // is presentation state and must never fail `open()`. NOTE: the Swift host always
        // runs `Initializer.initialize` (DB create + migrations) before `open()`, so this
        // does not race wallet creation.
        match slipstream_core::wallet_session::WalletSession::open(network, db_path) {
            Ok(session) => {
                if let Err(e) =
                    slipstream_core::scheduler::seed_progress_from_wallet(&inner.progress, &session)
                {
                    tracing::warn!(error = %e, "E-3 open-time snapshot seed failed — snapshot starts cold");
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "E-3 seed skipped (wallet not openable) — snapshot starts cold");
            }
        }
        tracing::info!(total_memory_bytes, "slipstream handle opened");

        Ok(Box::into_raw(Box::new(SlipstreamHandle {
            tor_startup: None,
            tor_startup_generation: None,
            inner,
            summary_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
            summary_refresh_inflight: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            // [#1806] Empty until the first successful recovery-balance read fills it.
            recovery_nets_cache: std::sync::Mutex::new(None),
            // Freshness baseline = the refresh COUNTER (0 on a fresh handle; the E-3 seed
            // above never bumps it) — a DB-seeded tip is persisted state, not freshness.
            tip_refreshes_at_run_start: std::sync::atomic::AtomicU64::new(0),
            tip_fresh: std::sync::atomic::AtomicBool::new(false),
            last_stop_at: std::sync::Mutex::new(None),
            alternate_servers: std::sync::Mutex::new(Vec::new()),
            post_flip_hold: std::sync::Mutex::new(PostFlipHold::default()),
        })))
    });
    unwrap_exc_or_null(res)
}

/// [v0.7 P1b] Sets the alternate lightwalletd servers for wire resilience.
///
/// - `handle`: non-null pointer returned by [`zcashlc_slipstream_open`].
/// - `uris`/`uris_len`: newline-separated `http(s)://host:port` list (UTF-8
///   bytes, no NUL terminator). Blank lines are ignored. Pass null/0 to clear.
///
/// The list is stored on the handle and merged into the engine config by every
/// subsequent [`zcashlc_slipstream_start`] (deduped against the primary — hosts
/// pass their FULL server list, selected server included). With a non-empty
/// list a pass opens with the ~1 s parallel probe (commit to the healthiest
/// server) and arms mid-pass wire-collapse failover. Tor passes ignore the list
/// inside the engine: probe and failover dial direct, which would bypass the
/// circuit. All-or-nothing: on any parse failure the stored list is unchanged
/// and `false` is returned (check [`zcashlc_get_last_error_message`]).
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
/// - If `uris` is non-null, it must be valid for reads for `uris_len` bytes (UTF-8,
///   alignment `1`), and its memory must not be mutated for the duration of the call.
/// - `uris_len` must be no larger than `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_set_alternate_servers(
    handle: *mut SlipstreamHandle,
    uris: *const u8,
    uris_len: usize,
) -> bool {
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_mut() }.ok_or_else(|| anyhow!("null handle"))?;
        let parsed: Vec<slipstream_core::config::Endpoint> = if uris.is_null() || uris_len == 0 {
            Vec::new()
        } else {
            std::str::from_utf8(unsafe { slice::from_raw_parts(uris, uris_len) })
                .map_err(|e| anyhow!("alternate servers UTF-8: {e}"))?
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| {
                    slipstream_core::config::Endpoint::parse_uri(l).map_err(|e| anyhow!("{e}"))
                })
                .collect::<Result<_, _>>()?
        };
        tracing::info!(count = parsed.len(), "v0.7 P1b alternate servers set");
        *handle
            .alternate_servers
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = parsed;
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// [B6] The anchor-retention floor for the slipstream engine: the NU6.3 activation
/// height, exactly the floor upstream's own `WalletDb::put_blocks` caller passes
/// (`zcash_client_sqlite`), so checkpoints on the anchor grid from activation
/// onward survive the engine's checkpoint downgrade/dooming/pruning.
/// The pool-migration engine pre-signs every transfer against a drawn boundary
/// anchor on that grid and proves it hours later — without this floor the
/// engine's persist path retains nothing (`EngineConfig.anchor_retention_height`
/// defaults to `None`) and the boundary checkpoint is pruned ~100 blocks behind
/// the tip, leaving `prove_transfer` in a permanent transient `AnchorNotFound`
/// retry and the scheduled migration stalled until expiry.
///
/// The grid's interval counts ZIP 318 reference blocks (144 on mainnet), which from NU7
/// activation span three blocks each; [`anchor_retention_policy`] builds the policy on this
/// floor with the network's block spacing, which places the grid's boundaries accordingly.
///
/// `None` (a network without NU6.3, e.g. a custom regtest without the upgrade)
/// keeps retention off — there are no boundary anchors to retain for. Generic
/// over [`Parameters`] (the slipstream handle stores the plain [`Network`]).
fn slipstream_anchor_retention_floor<P: Parameters>(network: &P) -> Option<u32> {
    network
        .activation_height(NetworkUpgrade::Nu6_3)
        .map(u32::from)
}

/// The anchor-retention policy of a wallet on `network`: the checkpoints on the grid of
/// [`anchor_retention_interval`], placed by the network's block spacing, from
/// [`slipstream_anchor_retention_floor`] upward. `None` where the network has no floor, so retention
/// stays off.
///
/// This is the one place the policy is built. The slipstream engine runs its own tree-update path
/// and the wallet-open reconcile (`retained_marks`) backfills the marks an older engine's flush
/// never persisted, so the grid they retain is the grid a migration anchors to only while both
/// come from here.
///
/// The two inputs fail differently. A coarser interval drops anchors a migration draws: an engine
/// on the ZIP 318 interval would drop most of a test network's. The spacing only places the
/// boundaries, three times as far apart from NU7 activation; a uniform spacing would retain every
/// multiple of the interval, a superset of them, which costs storage and loses no anchor.
pub(crate) fn anchor_retention_policy(network: NetworkParams) -> Option<AnchorRetention> {
    slipstream_anchor_retention_floor(&network).map(|floor| {
        AnchorRetention::new(
            BlockHeight::from(floor),
            zcash_protocol::zip318::BlockSpacing::for_network(&network),
            anchor_retention_interval(network),
        )
    })
}

/// Starts a Slipstream sync pass.
///
/// - `handle`: non-null pointer returned by [`zcashlc_slipstream_open`].
/// - `ufvk`/`ufvk_len`: UFVK string (UTF-8 bytes), or null/0 for a keyless update
///   (birthday is ignored when ufvk is null — account must already be imported).
/// - `birthday_height`: wallet birthday height (ignored when ufvk is null).
/// - `tor_dir`/`tor_dir_len`: dedicated Tor state directory (UTF-8 bytes) for the engine's
///   isolated circuits. Pass null/0 to sync directly (Tor off). When non-empty, the engine
///   bootstraps an arti client from it — a subdir SEPARATE from the old SDK's `TorClient`
///   directory (arti holds a state lock). Metadata calls then use isolated Tor circuits;
///   bulk block fetch stays direct (mirrors the old SDK's per-call Tor policy).
///
/// Can be called after [`zcashlc_slipstream_stop`] to restart. Cancels any in-flight
/// sync before spawning the new one.
/// Each start reads the OHTTP configuration installed at that moment (`zcashlc_ohttp_configure`)
/// and the pass keeps it; a configuration installed later applies from the next start.
/// Returns `true` on success, `false` on error
/// (check [`zcashlc_get_last_error_message`] for the error text).
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
/// - If `ufvk` is non-null, it must be valid for reads for `ufvk_len` bytes (UTF-8,
///   alignment `1`), and its memory must not be mutated for the duration of the call.
/// - If `tor_dir` is non-null, it must be valid for reads for `tor_dir_len` bytes (UTF-8,
///   alignment `1`), and its memory must not be mutated for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_start(
    handle: *mut SlipstreamHandle,
    ufvk: *const u8,
    ufvk_len: usize,
    birthday_height: u64,
    tor_dir: *const u8,
    tor_dir_len: usize,
) -> bool {
    unsafe {
        start_slipstream(
            handle,
            ufvk,
            ufvk_len,
            birthday_height,
            tor_dir,
            tor_dir_len,
            None,
        )
    }
}

unsafe fn start_slipstream(
    handle: *mut SlipstreamHandle,
    ufvk: *const u8,
    ufvk_len: usize,
    birthday_height: u64,
    tor_dir: *const u8,
    tor_dir_len: usize,
    startup: Option<&FfiSlipstreamTorStartupV1>,
) -> bool {
    // SAFETY: callers must respect mutability rules on the Swift side so that observing
    // a panic from another thread does not leave the handle in an inconsistent state.
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_mut() }.ok_or_else(|| anyhow!("null handle"))?;

        if let Some(startup) = startup {
            if startup.snapshot().status != ZCASHLC_TOR_STARTUP_PENDING
                || tor_dir.is_null()
                || tor_dir_len == 0
            {
                return Ok(false);
            }
            if handle
                .tor_startup_generation
                .is_some_and(|generation| startup.control.snapshot().generation <= generation)
            {
                startup.control.cancel();
                return Ok(false);
            }
        }
        if let Some(previous) = handle.tor_startup.take() {
            previous.cancel();
        }
        if let Some(startup) = startup {
            handle.tor_startup = Some(startup.control.clone());
            handle.tor_startup_generation = Some(startup.control.snapshot().generation);
        }

        // [API v2.1 E-2] Tip-freshness bookkeeping (shouldMarkChainTipUpdated parity):
        // capture the refresh-counter baseline BEFORE the pass starts — a later advance
        // proves THIS run persisted a freshly-fetched tip (even when the fetched height
        // equals the E-3 DB-seeded one). Freshness survives a stop→start hop shorter than
        // `tip_fresh_stop_window` (quick background hop); a longer gap re-masks until the new
        // pass proves the tip.
        let refreshes_now = handle.inner.progress.tip_refreshes();
        handle
            .tip_refreshes_at_run_start
            .store(refreshes_now, std::sync::atomic::Ordering::Relaxed);
        let stop_window =
            tip_fresh_stop_window(&handle.inner.network, handle.inner.progress.chain_tip());
        let stale_stop = handle
            .last_stop_at
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map(|t| t.elapsed() >= stop_window)
            .unwrap_or(false);
        if stale_stop {
            handle
                .tip_fresh
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }

        let h = &mut handle.inner;
        // Cancel any in-flight task, and wait out its write-behind commit, before spawning the new
        // session. [B4-16 drain] The commit runs in `spawn_blocking` and cannot be cancelled; the
        // new pass's first writes must never collide with an orphan ("database is locked" at pass
        // start), and no orphan Scanned-mark may land after this point.
        // [MOB-1850] The engine's report is deliberately ignored HERE: a start proceeds either way,
        // as it always has (a same-handle restart is safe). Only the stop-then-mutate callers act
        // on a verdict, which they get from a stop, and a pass this start could not wait out stays
        // on the engine's record, so the next stop still answers for it.
        let _ = h.quiesce_before_start(SLIPSTREAM_STOP_BUDGET);
        *h.state.lock().unwrap_or_else(|p| p.into_inner()) = SyncState::Syncing;

        let ufvk_str: Option<String> = if ufvk.is_null() || ufvk_len == 0 {
            None
        } else {
            Some(
                std::str::from_utf8(unsafe { slice::from_raw_parts(ufvk, ufvk_len) })
                    .map_err(|e| anyhow!("ufvk UTF-8: {e}"))?
                    .to_string(),
            )
        };

        // ── T-Tor.3: engine-owned Tor (mirrors the old SDK's per-call Tor setup) ──
        // Swift passes a non-empty `tor_dir` — a DEDICATED slipstream Tor state subdir,
        // separate from the old SDK's TorRuntime dir to avoid an arti state-lock clash —
        // ONLY when Tor is enabled at start() time; empty/null = Tor off (direct).
        let tor_dir_opt: Option<std::path::PathBuf> = if tor_dir.is_null() || tor_dir_len == 0 {
            None
        } else {
            Some(
                Path::new(OsStr::from_bytes(unsafe {
                    slice::from_raw_parts(tor_dir, tor_dir_len)
                }))
                .to_path_buf(),
            )
        };

        // The engine reads a network the library holds to the version 2 envelope through the
        // library's verifier, never the version 1 envelope: handed over before the session
        // (normally done already when the app configured OHTTP; fails closed).
        ohttp_pq::hand_off_to_engine(ohttp_engine::engine(), ohttp_pq::HandOff::AcceptedOnly)?;
        // The OHTTP configuration the app installed, as it stands at this start: the pass keeps
        // it, and the next start reads the installed one again.
        #[allow(unused_mut)] // `mut` is only used under the `gpu` feature below.
        let mut cfg = slipstream_core::config::EngineConfig::new(
            h.network,
            h.wallet_db_path.clone(),
            h.endpoint.clone(),
            (*ohttp_config::installed_networks()).clone(),
        )
        // T8.4: derate fetch/split budgets on <3 GiB devices from the open-time
        // physical-memory hint (0 = unknown → defaults). Explicit field overrides win.
        .scaled_for_device_memory(h.total_memory_bytes);

        // [B6] Anchor-retention policy — see `slipstream_anchor_retention_floor`:
        // without it the engine retains no anchor checkpoints and every scheduled
        // migration transfer's drawn boundary is pruned before proving time.
        //
        // The policy is the one this crate builds for the wallet itself (see
        // `anchor_retention_policy`), NOT one chosen here. The engine runs its own
        // tree-update path rather than calling `ll::wallet::put_blocks`, so it does
        // not see the wallet's setting: building it from the same function is what
        // keeps the two from retaining different grids. A coarser interval would
        // drop anchors a transfer is drawn to; the spacing only places the
        // boundaries (from NU7 activation each reference block spans three
        // blocks), and a uniform one would retain a superset of them, costing
        // storage and no anchor.
        cfg.anchor_retention = anchor_retention_policy(NetworkParams::Standard(h.network));

        // v0.3 : GPU Orchard subtree offload. Compiled only with `--features gpu`;
        // opt in at runtime via the ZCASH_GPU_SUBTREE env var (the dev A/B for the device
        // matrix — set it in the Xcode scheme for v0.3, unset for v0.2). The capability
        // auto-gate (calibration probe) supersedes this once tuned. No-op without the
        // feature (build_orchard_subtrees falls back to CPU regardless).
        #[cfg(feature = "gpu")]
        {
            cfg.gpu_subtree = std::env::var("ZCASH_GPU_SUBTREE")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            tracing::info!(
                gpu_subtree = cfg.gpu_subtree,
                "v0.3 GPU offload config (feature=gpu)"
            );
        }

        // v0.4 : Plan A graft + Plan B batch — DEFAULT ON since 2026-07-05
        // (P3 gates passed 100%). The env toggles are now KILL SWITCHES
        // (`=0` disables) and the dev A/B lever. Mirrors ZCASH_GPU_SUBTREE.
        cfg.graft_subtree = std::env::var("ZCASH_GRAFT_SUBTREE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(cfg.graft_subtree);
        cfg.batch_combine = std::env::var("ZCASH_BATCH_COMBINE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(cfg.batch_combine);
        // [#1806] ZCASH_BATCH_DECRYPT / ZCASH_ENDO_MUL removed: the zodl-inc/slipstream
        // repoint dropped `EngineConfig::batch_decrypt`/`endo_mul` — upstream adopted
        // batched-trial-decryption GLV unconditionally and retired the vendored orchard
        // fork these knobs configured. No replacement field exists; the env vars are now
        // inert (left unhandled intentionally rather than silently repurposed).
        // v0.5 scan-pacer lever : local chunk-boundary treestates
        // (one seed fetch per range instead of one RPC per boundary).
        // Default OFF until the A/B + audit gates.
        cfg.local_treestate = std::env::var("ZCASH_LOCAL_TREESTATE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(cfg.local_treestate);
        tracing::info!(
            graft_subtree = cfg.graft_subtree,
            batch_combine = cfg.batch_combine,
            local_treestate = cfg.local_treestate,
            "v0.4/v0.5 lever config"
        );

        // v0.7 P1b : alternate servers → probe-then-commit + wire failover.
        // Deduped against the CURRENT primary (hosts pass their full server list;
        // the selected server is usually in it — after a switchTo the filter
        // re-derives against the new primary automatically). Tor passes ignore
        // these inside the engine: probe/failover dial direct, which would
        // bypass the circuit.
        {
            let alternates = handle
                .alternate_servers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            cfg.alternate_endpoints = alternates
                .into_iter()
                .filter(|e| *e != cfg.endpoint)
                .collect();
            tracing::info!(
                alternates = cfg.alternate_endpoints.len(),
                wire_failover = cfg.wire_failover,
                "v0.7 wire config"
            );
        }

        // ── Build the session config + reporting sink, then spawn the engine session ──────
        // The orchestration (resilient Tor bootstrap + initial pass + tip-following + mempool)
        // now lives in slipstream_core::session::run_session. This FFI only marshals C args,
        // builds the config + the reporting sink (the handle's existing progress/state/event
        // Arcs), and spawns the engine's session on the handle runtime.
        // [#1806] `SessionConfig.account` was retyped to `accounts: Vec<(UnifiedFullViewingKey,
        // BlockHeight)>` (typed multi-account sync_once) by the zodl-inc/slipstream repoint.
        // This FFI still exposes single-account semantics: parse the raw ufvk/birthday into
        // the typed pair and wrap it in a one-element Vec (empty = keyless follow-up call,
        // ufvk was null) — no multi-account surface added upward.
        let accounts: Vec<(UnifiedFullViewingKey, BlockHeight)> = match ufvk_str {
            Some(ufvk_str) => {
                // The message is fixed on purpose: the value is a viewing key, and neither it nor
                // the decoder's description of it may reach error text that ends up in app logs.
                let ufvk = UnifiedFullViewingKey::decode(&h.network, &ufvk_str)
                    .map_err(|_| anyhow!("The value did not decode as a valid UFVK"))?;
                let birthday = BlockHeight::try_from(birthday_height)
                    .map_err(|e| anyhow!("invalid birthday_height {}: {}", birthday_height, e))?;
                vec![(ufvk, birthday)]
            }
            None => Vec::new(),
        };
        // iOS sandboxes the app dir so fs-mistrust can trust it (mirrors the old SDK's
        // zcashlc_create_tor_runtime); elsewhere let Tor manage permissions. The engine stays
        // host-agnostic — a future Android FFI sets this field too.
        let tor = tor_dir_opt.map(|dir| slipstream_core::session::TorSessionConfig {
            dir,
            dangerously_trust_everyone: cfg!(target_os = "ios"),
        });
        let session_config = slipstream_core::session::SessionConfig {
            engine: cfg,
            accounts,
            tor,
        };
        let reporter = slipstream_core::session::SessionReporter {
            progress: std::sync::Arc::clone(&h.progress),
            state: std::sync::Arc::clone(&h.state),
            events: std::sync::Arc::clone(&h.events),
        };

        // B1 : spawn SUPERVISED — a panic in the session body becomes SyncState::Error(2)
        // + a tag=4/value=2 event instead of a silent death stuck at "Syncing" forever.
        let sup_state = std::sync::Arc::clone(&h.state);
        let sup_events = std::sync::Arc::clone(&h.events);
        if startup.is_some_and(|startup| startup.snapshot().status != ZCASHLC_TOR_STARTUP_PENDING) {
            *h.state.lock().unwrap_or_else(|p| p.into_inner()) = SyncState::Error(2);
            return Ok(false);
        }
        // OHTTP version 2 settings handed to the engine from now on apply from its next session.
        ohttp_engine::session_starting();
        h.task = Some(slipstream_core::ffi_handle::spawn_supervised(
            &h.runtime,
            slipstream_core::session::run_session_with_tor_startup(
                session_config,
                reporter,
                std::sync::Arc::clone(&h.pass_lock),
                handle.tor_startup.clone(),
            ),
            sup_state,
            sup_events,
        ));
        Ok(true)
    });
    let success = unwrap_exc_or(res, false);
    if !success {
        if let Some(startup) = startup {
            startup.fail_admission();
        }
    }
    success
}

/// Stops any in-flight Slipstream sync and waits, bounded, for the wallet file to fall quiet.
///
/// [MOB-1850] Returns what the stop found, by value: `settled` is 1 when every pass the engine had
/// aborted finished unwinding within the ten-second budget, `drained` is 1 when no wallet writer
/// was still in flight within its own ten seconds, and `settle_ms` and `drain_ms` say how long each
/// wait took. The stop was QUIESCENT only when both verdicts are 1. One that is not does not mean
/// the stop failed — the engine is Idle either way — it means the wallet file was never proved free
/// of the engine's own writers, so a caller about to mutate that file (import, delete, truncate)
/// should refuse rather than write on top of one. A stop that cannot run, on a null handle for
/// instance, returns all zeros, which is not quiescent. The handle remains live; poll
/// [`zcashlc_slipstream_snapshot`] to confirm state transitions to idle.
///
/// Both stop entry points request scan interruption between blocks. Unfinished scan work is
/// retried by the next session. This entry point expresses backgrounding or shutdown intent;
/// right before changing the wallet, use [`zcashlc_slipstream_stop_for_wallet_change`].
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_stop(
    handle: *mut SlipstreamHandle,
) -> FfiSlipstreamStopReport {
    // SAFETY: this function's contract is the helper's.
    unsafe { stop_slipstream(handle, slipstream_core::ffi_handle::SlipstreamHandle::stop) }
}

/// Stops any in-flight Slipstream sync for a wallet change: asks the running session to end its
/// scan at the next block, then stops exactly as [`zcashlc_slipstream_stop`] does and returns the
/// same report.
///
/// [MOB-2184] Call this, not [`zcashlc_slipstream_stop`], right before changing the wallet (adding
/// or removing an account, a rewind, a wipe, or reopening a handle on the same wallet), and refuse
/// the change unless `settled` and `drained` are both 1. Both entry points request interruption
/// between blocks, without writing unfinished scan work, which the next session retries. This
/// entry point identifies the host's intent to change the wallet; interruption alone does not
/// prove quiescence.
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_stop_for_wallet_change(
    handle: *mut SlipstreamHandle,
) -> FfiSlipstreamStopReport {
    // SAFETY: this function's contract is the helper's.
    unsafe {
        stop_slipstream(
            handle,
            slipstream_core::ffi_handle::SlipstreamHandle::stop_for_wallet_change,
        )
    }
}

/// The body the two C stops share: the tip-freshness stamp, then `stop` on the engine handle with
/// the stop budget, its report in its C form. A null handle, or a panic, answers all zeros.
///
/// # Safety
///
/// `handle` must be null, or a pointer returned by [`zcashlc_slipstream_open`] that has not been
/// freed and that no other FFI call is using at the same time.
unsafe fn stop_slipstream(
    handle: *mut SlipstreamHandle,
    stop: fn(
        &mut slipstream_core::ffi_handle::SlipstreamHandle,
        std::time::Duration,
    ) -> slipstream_core::ffi_handle::StopReport,
) -> FfiSlipstreamStopReport {
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_mut() }.ok_or_else(|| anyhow!("null handle"))?;
        if let Some(startup) = &handle.tor_startup {
            startup.cancel();
        }
        // [API v2.1 E-2] Stamp the stop: a start() within `tip_fresh_stop_window` keeps tip
        // freshness (quick background hop; parity with `SDKFlags.sdkStarted()` before NU7, which
        // keeps a flat 120 s window); a longer gap re-masks.
        *handle
            .last_stop_at
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
        // [MOB-1850] The engine settles every pass this handle has aborted and not yet watched
        // finish (not just the one in the slot), then drains its write-behind commit, which
        // abort() cannot cancel ([B4-16]), then goes Idle. Swift hops this call off the
        // cooperative pool, because both waits are real, bounded waits. The pass is stopped
        // either way; what the report says is whether the wallet file was PROVED quiescent,
        // which is the only thing a caller about to mutate it can act on.
        Ok(FfiSlipstreamStopReport::from(stop(
            &mut handle.inner,
            SLIPSTREAM_STOP_BUDGET,
        )))
    });
    unwrap_exc_or(res, FfiSlipstreamStopReport::default())
}

/// [MOB-1852] The freshness rule behind `SlipstreamHandle::tip_fresh_now`, kept free of the
/// handle so it can be tested as a table. A refresh proves the wallet-database tip moved; only
/// a completed ChainTip-priority scan (`spendable_hint == 1`) or a pass that reached Done
/// (`state == 3`) proves the database can also vouch for the spendable value at that tip —
/// between the two, `update_chain_tip` has queued the blocks up to the new tip as unscanned and
/// librustzcash reports every non-stabilized note as unspendable, so lifting the mask at the
/// refresh would uncover a transient zero. A latched tip stays fresh for the run.
fn fresh_tip_decision(
    latched: bool,
    refresh_advanced: bool,
    state: u8,
    spendable_hint: u8,
) -> bool {
    if latched {
        return true;
    }
    state == 3 || (refresh_advanced && spendable_hint == 1)
}

/// Reads a snapshot of current Slipstream progress atomics (non-blocking, poll-based — D8).
///
/// Returns a zero-filled struct on null handle.
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed, or null (in which case a zeroed struct is returned).
/// - `handle` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_snapshot(
    handle: *const SlipstreamHandle,
) -> FfiSlipstreamSnapshot {
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_ref() }.ok_or_else(|| anyhow!("null handle"))?;
        // Delegate to the inner handle's snapshot() and copy fields into the
        // cbindgen-visible FfiSlipstreamSnapshot defined in this file.
        let s = handle.inner.snapshot();
        Ok(FfiSlipstreamSnapshot {
            chain_tip: s.chain_tip,
            fetched_blocks: s.fetched_blocks,
            scanned_blocks: s.scanned_blocks,
            enhanced_txs: s.enhanced_txs,
            current_range_end: s.current_range_end,
            state: s.state,
            pass_total_blocks: s.pass_total_blocks,
            spendable_hint: s.spendable_hint,
            ranges_completed: s.ranges_completed,
            is_recovering: s.is_recovering,
            progress_permille: s.progress_permille,
            stalled_seconds: s.stalled_seconds,
            tip_fresh: if handle.tip_fresh_now(s.state, s.spendable_hint) {
                1
            } else {
                0
            },
            tx_set_version: s.tx_set_version,
        })
    });
    unwrap_exc_or(res, FfiSlipstreamSnapshot::default())
}

impl SlipstreamHandle {
    /// [API v2.1 E-2] Lazily evaluates + latches tip freshness — the `shouldMarkChainTipUpdated`
    /// semantics the SDK derived host-side, tightened by [MOB-1852]; the rule itself is
    /// `fresh_tip_decision`:
    /// - already fresh → stays fresh (until a stop→start gap of `tip_fresh_stop_window` or more
    ///   re-masks in `start()`);
    /// - the refresh counter advanced past its `start()` baseline AND this pass has completed a
    ///   ChainTip-priority range (`spendable_hint == 1`) → fresh. The engine bumps the counter
    ///   only AFTER `session.update_chain_tip` succeeds, so an advance proves THIS run refreshed
    ///   the wallet-DB tip (counter-based so the E-3 DB-seeded tip can neither fake freshness nor
    ///   mask a refresh that fetched the same height); the hint proves the database has been
    ///   scanned to that tip, without which it reports every non-stabilized note as unspendable;
    /// - otherwise → trust only a pass that reached Done (state 3): `sync_once` cannot
    ///   complete without `update_chain_tip` having succeeded and the tip range scanned.
    fn tip_fresh_now(&self, state: u8, spendable_hint: u8) -> bool {
        use std::sync::atomic::Ordering;
        let latched = self.tip_fresh.load(Ordering::Relaxed);
        let advanced = self.inner.progress.tip_refreshes()
            > self.tip_refreshes_at_run_start.load(Ordering::Relaxed);
        let fresh = fresh_tip_decision(latched, advanced, state, spendable_hint);
        if fresh && !latched {
            self.tip_fresh.store(true, Ordering::Relaxed);
        }
        fresh
    }
}

/// [API v2 §4.5] Notifies the engine that the HOST changed the wallet's transaction set
/// outside a sync pass — e.g. it stored a just-broadcast transaction. The engine responds by
/// emitting a FoundTransactions event (tag 5) through its normal event channel, so every
/// host's single event loop sees the pending transaction immediately and uniformly instead of
/// waiting for the next mempool/scan round. Returns `true` on success, `false` on a null
/// handle or internal panic.
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_notify_tx_change(
    handle: *mut SlipstreamHandle,
) -> bool {
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_ref() }.ok_or_else(|| anyhow!("null handle"))?;
        // [E-4] The version counter is the primary signal (snapshot-carried, loss-proof);
        // the tag-5 event stays for hosts that consume the ring.
        handle.inner.progress.bump_tx_set_version();
        handle
            .inner
            .push_event(slipstream_core::ffi_handle::FfiSlipstreamEvent { tag: 5, value: 0 });
        Ok(true)
    });
    unwrap_exc_or(res, false)
}

/// [API v2.1 E-6] The engine-owned wallet-provisioning anchor (policy in slipstream-core
/// `anchor.rs`): the chain facts a host needs BEFORE creating/restoring a wallet, with the
/// offline fallback policy INSIDE — no host re-implements provisioning math.
///
/// - `intent` = 1 (RESTORE, with `birthday`): `height` = the live chain tip to provision as
///   `recover_until`; offline ⇒ `max(fallback_checkpoint_height, birthday + 1)` (a restore
///   must NEVER get a NULL recover_until — the syncLogsMac9 rule). `treestate` is null (the
///   host keeps its birthday checkpoint).
/// - `intent` = 0 (NEW wallet): `height` + serialized `TreeState` protobuf = the reorg-safe
///   recent tree state (`tip − 100`, floored at Sapling activation); offline ⇒ `height` 0 +
///   null `treestate` (the host keeps its bundled checkpoint defaults).
///
/// A server tip or tree-state height above `i32::MAX` resolves as offline, so `height` is above
/// `i32::MAX` only when `birthday` or `fallback_checkpoint_height` is.
///
/// Handle-less by design: provisioning happens BEFORE [`zcashlc_slipstream_open`] in the
/// host init flow, and `importAccount` must not serialize against the live handle. Creates
/// a short-lived runtime and blocks until resolved (typically one round-trip; the direct
/// path is a SINGLE attempt — the offline fallback IS the retry policy). When `tor_dir` is
/// non-empty the identifying fetches ride an isolated Tor circuit; a requested-but-failed
/// Tor bootstrap resolves OFFLINE — never a de-anonymising direct retry. A `server_host` that
/// is the gateway of a network in the installed OHTTP configuration (`zcashlc_ohttp_configure`)
/// is reached through OHTTP.
///
/// Returns null only on invalid arguments or an internal panic. Free with
/// [`zcashlc_slipstream_free_restore_anchor`].
///
/// # Safety
///
/// - `server_host` must be non-null and valid for reads for `server_host_len` bytes (UTF-8).
/// - If `tor_dir` is non-null, it must be valid for reads for `tor_dir_len` bytes (UTF-8).
/// - Neither buffer may be mutated for the duration of the call.
/// - Call [`zcashlc_slipstream_free_restore_anchor`] to free the returned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_restore_anchor(
    server_host: *const u8,
    server_host_len: usize,
    server_port: u16,
    use_tls: bool,
    network_id: u32,
    intent: u8,
    birthday: u64,
    fallback_checkpoint_height: u64,
    tor_dir: *const u8,
    tor_dir_len: usize,
) -> *mut FfiRestoreAnchor {
    let res = catch_panic(|| {
        let host =
            std::str::from_utf8(unsafe { slice::from_raw_parts(server_host, server_host_len) })
                .map_err(|e| anyhow!("server_host UTF-8: {e}"))?;
        let network = if network_id == 1 {
            MainNetwork
        } else {
            TestNetwork
        };
        let endpoint = slipstream_core::config::Endpoint {
            host: host.to_string(),
            port: server_port,
            tls: use_tls,
        };
        let tor_dir_opt: Option<std::path::PathBuf> = if tor_dir.is_null() || tor_dir_len == 0 {
            None
        } else {
            Some(
                Path::new(OsStr::from_bytes(unsafe {
                    slice::from_raw_parts(tor_dir, tor_dir_len)
                }))
                .to_path_buf(),
            )
        };
        let intent = if intent == 1 {
            slipstream_core::anchor::AnchorIntent::Restore {
                birthday,
                fallback_checkpoint: fallback_checkpoint_height,
            }
        } else {
            slipstream_core::anchor::AnchorIntent::New
        };

        // A server that is the gateway of a network the app configured is reached through OHTTP,
        // version 2 networks through the library's verifier (as at a sync start).
        ohttp_pq::hand_off_to_engine(ohttp_engine::engine(), ohttp_pq::HandOff::AcceptedOnly)?;
        let ohttp = ohttp_config::installed_networks();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| anyhow!("tokio runtime: {e}"))?;
        let anchor = runtime.block_on(async {
            let tor_conn = match &tor_dir_opt {
                Some(dir) => {
                    match slipstream_core::connector::TorConn::bootstrap(dir, false, None).await {
                        Ok(t) => Some(t),
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "anchor: Tor bootstrap failed — resolving OFFLINE (no direct fallback)"
                            );
                            return slipstream_core::anchor::offline_anchor(intent);
                        }
                    }
                }
                None => None,
            };
            slipstream_core::anchor::restore_anchor(
                &ohttp,
                &endpoint,
                network.into(),
                intent,
                tor_conn.as_ref(),
            )
            .await
        });

        let (ts_ptr, ts_len) = match anchor.treestate {
            Some(ts) => ptr_from_vec(ts.encode_to_vec()),
            None => (std::ptr::null_mut(), 0),
        };
        Ok(Box::into_raw(Box::new(FfiRestoreAnchor {
            height: anchor.height,
            treestate: ts_ptr,
            treestate_len: ts_len,
        })))
    });
    unwrap_exc_or_null(res)
}

/// Frees an [`FfiRestoreAnchor`] returned by [`zcashlc_slipstream_restore_anchor`].
///
/// # Safety
///
/// - If `ptr` is non-null, it must be a pointer returned by
///   [`zcashlc_slipstream_restore_anchor`] that has not previously been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_free_restore_anchor(ptr: *mut FfiRestoreAnchor) {
    if !ptr.is_null() {
        let anchor = unsafe { Box::from_raw(ptr) };
        free_ptr_from_vec(anchor.treestate, anchor.treestate_len);
        drop(anchor);
    }
}

/// [#1806] Upper bound on the post-restore balance hold (see [`PostFlipHold`] and
/// [`zcashlc_slipstream_wallet_summary`]). Generous relative to the observed ~30 s
/// summary-availability gap after a restore completes, but bounded so a wedged engine can never
/// hold a stale balance indefinitely.
const POST_FLIP_HOLD_CAP: std::time::Duration = std::time::Duration::from_secs(120);

/// [#1806] The post-restore balance-hold latch. Right after a restore finishes, the engine flips
/// `is_recovering` 1→0 while the upstream `get_wallet_summary` still returns `None` for ~30 s
/// (scan-progress for the just-finalized range is not yet computable). Without intervention the
/// FFI serves EMPTY balances for that window and the just-restored funds visibly vanish
/// (MOB-1513 E2-FIX). This latch lets the summary path keep serving the engine-owned recovery
/// view across that gap, under strict safety gates. One-shot: `Idle → Engaged → Released`, and
/// `Released` is terminal for the handle's life (a second restore in the same session does not
/// re-arm it).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum HoldLatch {
    /// No qualifying `is_recovering 1→0` flip has engaged the hold yet.
    #[default]
    Idle,
    /// A flip whose recovery override was serving a non-zero value engaged the hold at `flip_at`.
    Engaged { flip_at: std::time::Instant },
    /// The hold is permanently consumed: either the first upstream `Some` after the flip won
    /// (upstream truth thereafter), or an unmined outgoing spend was detected. Never re-engages.
    Released,
}

/// [#1806] Per-handle post-restore hold state: the latch, the last-observed recovery flag (for
/// 1→0 edge detection), and the heights of the most recent non-`None` upstream summary (reused
/// when the hold synthesizes its balance-only summary, since the Swift bridge drops any summary
/// with `fully_scanned_height < 0`). Guarded by the handle's `post_flip_hold` mutex — the same
/// synchronization the sibling caches use. See [`zcashlc_slipstream_wallet_summary`] for the full
/// policy and its bounds.
///
/// Cold-start edge (ACCEPTED, documented here per the E2-FIX spec): if the PROCESS restarts
/// during the ~30 s post-flip window, no `1→0` flip is observed on the fresh handle, so the latch
/// never engages and the pre-hold behavior (serve the transient empty summary until upstream
/// returns `Some`) applies. That is the same brief exposure a host tolerated before this fix, and
/// far rarer than the steady-state flip the hold covers. The durable fix is slipstream-core
/// finalizing the restore handoff before it flips `is_recovering` (MOB-1513 E2-FIX spec).
#[derive(Debug, Default)]
struct PostFlipHold {
    /// Last observed `is_recovering` flag, for 1→0 edge detection. `None` until the first
    /// summary call on this handle observes a snapshot.
    last_is_recovering: Option<bool>,
    /// The hold latch.
    latch: HoldLatch,
    /// `(chain_tip_height, fully_scanned_height)` from the most recent non-`None` upstream
    /// summary. `None` until the first `Some` upstream summary resolves.
    last_heights: Option<(i32, i32)>,
}

/// [#1806] Per-account unmined-outgoing-spend status for the post-restore hold's safety gate.
/// The recovery view counts only MINED reconciled deltas, so it does not subtract a pending
/// (unmined) outgoing spend — holding across one would over-show a stale-high balance. `Unknown`
/// (the spend query failed / was contended) is treated as "cannot verify": the hold is suspended
/// for this tick WITHOUT releasing the latch, so a later successful check can resume it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum UnminedSpendStatus {
    Absent,
    Present,
    Unknown,
}

/// [#1806] What the summary path serves for this tick, decided by [`decide_summary_serving`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum SummaryServe {
    /// Serve the resolved upstream summary unchanged (a real `Some` → real balances; a `None`
    /// → the empty `none()` sentinel). No recovery override — the pre-hold behavior.
    Upstream,
    /// Recovering (`is_recovering == 1`): replace every account balance with the recovery-view
    /// net (the pre-existing unconditional override).
    RecoveringOverride,
    /// Post-restore hold: the upstream summary is transiently `None` but the latch is engaged,
    /// within the cap, and no unmined outgoing spend is pending — synthesize a balance-only
    /// summary from the recovery-view nets so the restored funds do not vanish.
    HoldOverride,
}

/// [#1806] Freshness-tagged classification of the resolved upstream summary. The summary served
/// to hosts comes from a RATIONED cache, so a `Some` observed at a given tick may be STALE — its
/// walk started before the `is_recovering 1→0` flip and therefore predates the restored notes.
/// Releasing the hold on such a stale `Some` (or serving it raw) would re-expose the very ~30 s
/// empty/regressed window the hold exists to cover (MOB-1513 E2-FIX / C1). The latch may be
/// released only by a `Some` KNOWN to be post-flip (`FreshSome`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum UpstreamKind {
    /// The cache walked to `None` (no balance data) — regardless of when the walk ran.
    None,
    /// A `Some` whose walk STARTED while the engine was still recovering (pre-flip). Not yet
    /// trustworthy: treated exactly like `None` by the hold (do not serve it, do not release).
    StaleSome,
    /// A `Some` whose walk started while NOT recovering (post-flip) — real, current balances.
    FreshSome,
}

/// [#1806] Classify the resolved upstream summary by presence + the recovery state its walk ran
/// under. `walked_while_recovering` is the `is_recovering` flag captured when the cache entry's
/// walk started; a `Some` produced during recovery is `StaleSome` (pre-flip), otherwise
/// `FreshSome`.
fn classify_upstream(summary_is_some: bool, walked_while_recovering: bool) -> UpstreamKind {
    if !summary_is_some {
        UpstreamKind::None
    } else if walked_while_recovering {
        UpstreamKind::StaleSome
    } else {
        UpstreamKind::FreshSome
    }
}

/// [#1806] Pure post-restore-hold state-machine step for the unified wallet summary. Factored out
/// of [`zcashlc_slipstream_wallet_summary`] so the whole serving policy — engage-on-flip,
/// first-`Some`-wins, cap expiry, and the unmined-spend safety gate — is exhaustively unit
/// testable with no engine, DB, or clock. Returns the next latch and the serve decision.
///
/// Inputs (this tick's observed facts):
/// - `is_recovering`: the engine snapshot's recovery flag.
/// - `last_is_recovering`: the previous tick's flag (for 1→0 edge detection); `None` on the
///   first observation on this handle.
/// - `upstream`: freshness-tagged classification of the resolved summary (see [`UpstreamKind`]);
///   only a `FreshSome` (post-flip) releases the latch.
/// - `prior_recovery_nonzero`: whether the recovery override had been serving a non-zero value
///   just before the flip (only consulted AT the flip; guards case (f) — nothing to hold).
/// - `spend`: per-account unmined-outgoing-spend status (only consulted while holding).
/// - `latch`: the current latch.
/// - `now`: the current instant (engages the latch at `flip_at = now`, and measures the cap).
/// - `cap`: the hold's upper time bound.
fn decide_summary_serving(
    is_recovering: bool,
    last_is_recovering: Option<bool>,
    upstream: UpstreamKind,
    prior_recovery_nonzero: bool,
    spend: UnminedSpendStatus,
    latch: HoldLatch,
    now: std::time::Instant,
    cap: std::time::Duration,
) -> (HoldLatch, SummaryServe) {
    // Recovering: the pre-existing unconditional override. The latch only ever engages at the
    // 1→0 edge below, so while recovering it passes through untouched.
    if is_recovering {
        return (latch, SummaryServe::RecoveringOverride);
    }

    // Not recovering.
    // (1) Engage on a 1→0 edge whose recovery override had been serving a non-zero value. One-
    //     shot: only `Idle` can engage, so a second restore in the same session never re-arms it,
    //     and case (f) (prior override was zero → nothing worth holding) is filtered out here.
    let mut latch = latch;
    let flipped = last_is_recovering == Some(true);
    if flipped && latch == HoldLatch::Idle && prior_recovery_nonzero {
        latch = HoldLatch::Engaged { flip_at: now };
    }

    // (2) Only a FRESH post-flip `Some` releases the latch: upstream truth wins thereafter, even if
    //     lower than the recovery view. A STALE cached `Some` (its walk started pre-flip, so it
    //     predates the restored notes — C1) is NOT trustworthy yet: treat it exactly like `None`
    //     below and keep holding, covering the window where the rationed cache still serves the
    //     pre-flip `Some`.
    if matches!(upstream, UpstreamKind::FreshSome) {
        if matches!(latch, HoldLatch::Engaged { .. }) {
            latch = HoldLatch::Released;
        }
        return (latch, SummaryServe::Upstream);
    }

    // (3) Upstream is `None` or `StaleSome` — evaluate the hold.
    match latch {
        HoldLatch::Engaged { flip_at } => {
            if now.saturating_duration_since(flip_at) > cap {
                // Cap expired: suspend the hold, serve empty (pre-hold behavior). The latch stays
                // Engaged-but-inert — `flip_at` is fixed so it never serves again and, being
                // non-`Idle`, never re-engages.
                (latch, SummaryServe::Upstream)
            } else {
                match spend {
                    // No pending spend: safe to surface the recovery-view balances.
                    UnminedSpendStatus::Absent => (latch, SummaryServe::HoldOverride),
                    // A pending unmined outgoing spend would make the mined-only recovery view
                    // over-show. End the hold PERMANENTLY (do not re-engage) and serve empty.
                    UnminedSpendStatus::Present => (HoldLatch::Released, SummaryServe::Upstream),
                    // Could not verify: suspend this tick but keep the latch, so a later
                    // successful check resumes — never hold on an unverified spend state.
                    UnminedSpendStatus::Unknown => (latch, SummaryServe::Upstream),
                }
            }
        }
        // Never engaged (cold start / case (e)) or already released: pre-hold behavior.
        HoldLatch::Idle | HoldLatch::Released => (latch, SummaryServe::Upstream),
    }
}

/// [#1806] The `v_transactions` query behind [`read_unmined_spend_accounts`], split out so it can
/// be unit-tested against an in-memory `v_transactions`-shaped table. Returns the set of accounts
/// with an UNMINED, UNEXPIRED, outgoing (note-spending) transaction — the post-restore hold's
/// safety gate. Derived from `v_transactions` (the same view family the recovery balance reads):
/// an outgoing spend is `spent_note_count > 0` (mirrors librustzcash's spent-notes clause),
/// unmined is `mined_height IS NULL`, and the view's own `expired_unmined` flag supplies
/// tx-expiry (mirrors `tx_unexpired_condition`). The returned UUIDs match the account keys of
/// `ext_slipstream_v_recovery_balance`.
fn read_unmined_spend_accounts_conn(
    conn: &rusqlite::Connection,
) -> anyhow::Result<std::collections::HashSet<[u8; 16]>> {
    let mut accounts = std::collections::HashSet::new();
    let mut stmt = conn
        .prepare(
            // `COALESCE(expired_unmined, 0) = 0`, NOT `expired_unmined = 0`: `expired_unmined` is
            // NULL when the tx's `expiry_height` is unknown (e.g. an un-enhanced pending tx), and a
            // bare `= 0` silently drops NULL rows — letting such a hazard slip the gate (M1). NULL
            // ⇒ treat as not-yet-expired ⇒ a hazard the hold must respect.
            "SELECT DISTINCT account_uuid FROM v_transactions \
             WHERE mined_height IS NULL AND spent_note_count > 0 \
             AND COALESCE(expired_unmined, 0) = 0",
        )
        .map_err(|e| anyhow!("unmined-spend prepare: {}", e))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| anyhow!("unmined-spend query: {}", e))?;
    while let Some(row) = rows
        .next()
        .map_err(|e| anyhow!("unmined-spend row: {}", e))?
    {
        let uuid: Vec<u8> = row
            .get(0)
            .map_err(|e| anyhow!("unmined-spend uuid: {}", e))?;
        if let Ok(uuid16) = <[u8; 16]>::try_from(uuid.as_slice()) {
            accounts.insert(uuid16);
        }
    }
    Ok(accounts)
}

/// [#1806] Open `db_path` with the same 250 ms busy timeout as the recovery-balance read and run
/// [`read_unmined_spend_accounts_conn`]. Errors (including busy contention) propagate so the
/// caller can treat them as [`UnminedSpendStatus::Unknown`] — never as "no spend".
fn read_unmined_spend_accounts(
    db_path: &std::path::Path,
) -> anyhow::Result<std::collections::HashSet<[u8; 16]>> {
    let conn =
        rusqlite::Connection::open(db_path).map_err(|e| anyhow!("unmined-spend open: {}", e))?;
    conn.busy_timeout(std::time::Duration::from_millis(250))
        .map_err(|e| anyhow!("unmined-spend busy_timeout: {}", e))?;
    read_unmined_spend_accounts_conn(&conn)
}

/// [#1806] The testable core of [`zcashlc_slipstream_wallet_summary`]'s serve path: given this
/// tick's classified upstream, the hold state, and DB access, it runs the I1 gates and the
/// [`decide_summary_serving`] state machine, then builds the summary to serve. Extracted so the
/// WIRING (classify → gate → decide → build) can be driven in tests with a fabricated cache
/// classification + a real fixture DB — the seam the pure-function tests alone cannot cover (C1).
///
/// `build_upstream` marshals the resolved upstream summary (a real `Some`, or the empty `none()`
/// sentinel) and is invoked ONLY for the `Upstream`/`RecoveringOverride` decisions — never for a
/// synthesized hold. The DB reads (recovery-view nets, unmined-spend gate) run against `db_path`.
///
/// `ironwood_active` says whether NU6.3 is active at the chain tip; it selects which pool carries
/// the collapsed recovery net (see [`ffi::AccountBalance::override_with_recovery_net`]).
///
/// I1: the unmined-spend query and the `prior_recovery_nonzero` scan run ONLY when the hold could
/// actually serve this tick (engaged-or-engaging, within cap, upstream not `FreshSome`) — never on
/// an ordinary `None`-serving tick with an idle/released latch — so there is no per-tick DB hit or
/// warn spam on a wallet that is merely between balances, and the warn is bounded by the 120 s cap.
#[allow(clippy::too_many_arguments)]
fn serve_wallet_summary(
    is_recovering: bool,
    ironwood_active: bool,
    upstream: UpstreamKind,
    hold_heights: Option<(i32, i32)>,
    last_is_recovering: Option<bool>,
    latch_in: HoldLatch,
    now: std::time::Instant,
    cap: std::time::Duration,
    db_path: &std::path::Path,
    recovery_nets_cache: &std::sync::Mutex<Option<std::collections::HashMap<[u8; 16], i64>>>,
    build_upstream: impl FnOnce() -> anyhow::Result<*mut ffi::WalletSummary>,
) -> anyhow::Result<(HoldLatch, *mut ffi::WalletSummary)> {
    // `prior_recovery_nonzero` is consulted only at the flip (Idle + flipped), so gate the
    // in-memory scan there — it must not run on every tick (I1).
    let flipped = !is_recovering && last_is_recovering == Some(true);
    let prior_recovery_nonzero = if flipped && latch_in == HoldLatch::Idle {
        recovery_nets_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|m| m.values().any(|&v| v > 0))
            .unwrap_or(false)
    } else {
        false
    };

    // Whether the hold could serve `HoldOverride` this tick — this gates the unmined-spend DB read
    // (I1). `FreshSome` is excluded: it releases rather than holds, so its gate never runs.
    let engaging = flipped && latch_in == HoldLatch::Idle && prior_recovery_nonzero;
    let engaged_now = matches!(latch_in, HoldLatch::Engaged { .. }) || engaging;
    let within_cap = match latch_in {
        HoldLatch::Engaged { flip_at } => now.saturating_duration_since(flip_at) <= cap,
        _ => true,
    };
    let hold_window =
        !is_recovering && engaged_now && within_cap && !matches!(upstream, UpstreamKind::FreshSome);
    let spend_status = if hold_window {
        match read_unmined_spend_accounts(db_path) {
            Ok(set) if set.is_empty() => UnminedSpendStatus::Absent,
            Ok(_) => UnminedSpendStatus::Present,
            Err(e) => {
                tracing::warn!(error = %e, "unmined-spend gate read failed; suspending hold this tick");
                UnminedSpendStatus::Unknown
            }
        }
    } else {
        UnminedSpendStatus::Absent
    };

    let (latch_after, decision) = decide_summary_serving(
        is_recovering,
        last_is_recovering,
        upstream,
        prior_recovery_nonzero,
        spend_status,
        latch_in,
        now,
        cap,
    );

    // The bounded recovery-balance read + last-good fallback, shared by the recovering override and
    // the hold synthesis. 250 ms busy timeout (NOT the 5 s used elsewhere): under mid-restore write
    // contention a longer wait would pin the Swift engine actor. On ANY failure, fall back to the
    // last successfully-read nets (or an empty map, which zeroes every balance — safe).
    let resolve_recovery_nets = || -> std::collections::HashMap<[u8; 16], i64> {
        let read = || -> anyhow::Result<std::collections::HashMap<[u8; 16], i64>> {
            let conn = rusqlite::Connection::open(db_path)
                .map_err(|e| anyhow!("recovery balance open: {}", e))?;
            conn.busy_timeout(std::time::Duration::from_millis(250))
                .map_err(|e| anyhow!("recovery balance busy_timeout: {}", e))?;
            let mut nets: std::collections::HashMap<[u8; 16], i64> =
                std::collections::HashMap::new();
            let mut stmt = conn
                .prepare("SELECT account_uuid, balance_zat FROM ext_slipstream_v_recovery_balance")
                .map_err(|e| anyhow!("recovery balance prepare: {}", e))?;
            let mut rows = stmt
                .query([])
                .map_err(|e| anyhow!("recovery balance query: {}", e))?;
            while let Some(row) = rows
                .next()
                .map_err(|e| anyhow!("recovery balance row: {}", e))?
            {
                let uuid: Vec<u8> = row
                    .get(0)
                    .map_err(|e| anyhow!("recovery balance uuid: {}", e))?;
                let net: i64 = row
                    .get(1)
                    .map_err(|e| anyhow!("recovery balance net: {}", e))?;
                if let Ok(uuid16) = <[u8; 16]>::try_from(uuid.as_slice()) {
                    nets.insert(uuid16, net);
                }
            }
            Ok(nets)
        };
        match read() {
            Ok(fresh) => {
                *recovery_nets_cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(fresh.clone());
                fresh
            }
            Err(e) => {
                tracing::warn!(error = %e, "recovery balance read failed; using cached/zero fallback");
                recovery_nets_cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                    .unwrap_or_default()
            }
        }
    };

    let summary_ptr = match decision {
        // Serve the resolved upstream summary unchanged (real `Some` balances, or the empty
        // `none()` sentinel). A `StaleSome` reaches here only in a non-hold latch state, where
        // serving today's cache is correct.
        SummaryServe::Upstream => build_upstream()?,
        // Recovering: marshal upstream, then REPLACE every slot with the recovery-view net.
        SummaryServe::RecoveringOverride => {
            let ptr = build_upstream()?;
            let nets = resolve_recovery_nets();
            let summary_mut = unsafe { &mut *ptr };
            for balance in summary_mut.account_balances_mut() {
                let net = nets.get(balance.uuid_bytes()).copied().unwrap_or(0);
                balance.override_with_recovery_net(net, ironwood_active);
            }
            ptr
        }
        // Post-restore hold: synthesize a balance-only summary from the FRESH recovery-view nets.
        // Needs real heights (Swift drops `fully_scanned_height < 0`); lacking them, serve the
        // empty sentinel — never the stale raw upstream, and never fabricate a height.
        // (M2) The synthesis carries one slot per recovery-view row, so an account with no recovery
        // row is present-as-ABSENT during the hold (reads 0 via the SDK's `?? .zero`), not
        // present-as-zero. Benign for the host's migration read (it only asks whether Orchard > 0
        // — which the collapsed net deliberately does not answer post-activation), so the hold
        // does not re-plumb full account enumeration.
        SummaryServe::HoldOverride => match hold_heights {
            Some((chain_tip_h, fully_scanned_h)) => {
                let nets = resolve_recovery_nets();
                let entries: Vec<ffi::AccountBalance> = nets
                    .iter()
                    .map(|(uuid, net)| {
                        ffi::AccountBalance::recovery_only(*uuid, *net, ironwood_active)
                    })
                    .collect();
                ffi::WalletSummary::recovery_hold(entries, chain_tip_h, fully_scanned_h)
            }
            None => ffi::WalletSummary::none(),
        },
    };
    Ok((latch_after, summary_ptr))
}

/// [API v2 §0-5] The unified, PHASE-RESOLVING wallet summary for Slipstream hosts: one call
/// that is correct at every phase, so no host ever re-implements restore balance math.
///
/// - **Not recovering** → the upstream wallet summary, unchanged (identical to
///   [`zcashlc_get_wallet_summary`]).
/// - **Recovering** (the recent-first restore backfill; `snapshot.is_recovering == 1`) →
///   the upstream summary's per-account balances are REPLACED, because upstream balances
///   "may overestimate" mid-restore by documented design (a receipt is counted before its
///   spend is scanned). The replacement is the engine-owned `ext_slipstream_v_recovery_balance`
///   (Σ of FINAL, reconciled tx deltas — never over-shows, converges to the true total),
///   surfaced per the SDK's field-validated Direction-B mapping: the whole clamped net as
///   orchard spendable, everything else zero. Progress/heights fields pass through.
///
/// Returns null on error; a summary with `fully_scanned_height == -1` when the wallet has
/// no balance data yet.
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed, and must not be passed to two FFI calls at once.
/// - Call [`zcashlc_free_wallet_summary`] to free the memory associated with the returned
///   pointer when done using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_wallet_summary(
    handle: *const SlipstreamHandle,
    confirmations_policy: ffi::ConfirmationsPolicy,
) -> *mut ffi::WalletSummary {
    let handle = AssertUnwindSafe(handle);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_ref() }.ok_or_else(|| anyhow!("null handle"))?;
        let network = handle.inner.network;
        let db_path = handle.inner.wallet_db_path.clone();
        let snap = handle.inner.snapshot();

        // ── [API v2.1 E-1] Serve-cached + refresh policy — the walk is rationed HERE, so
        // hosts may call this whenever they like (per poll tick included):
        //   • no cache yet → ONE synchronous walk (in practice: the host's prepare/open-time
        //     call, when the engine is quiet);
        //   • cache exists → serve it immediately, and — when the pass crossed a range
        //     boundary, the state changed, or (outside a scan) the idle TTL elapsed — spawn
        //     ONE background walk (plain thread; owns only clones + Arcs, so it is safe
        //     against `free()` racing it) that swaps the cache for later calls.
        // Between boundaries while Syncing, NO walk ever runs: the T5.5
        // no-summary-while-scanning invariant, now engine-owned. The recovery-balance
        // REPLACEMENT below still re-reads the cheap view on every call, so a recovering
        // host sees the per-tick climb; [#1806] only bounds that read and adds a
        // contended-read fallback cache — it is not a serve-cached policy.
        let cached: Option<SummaryCacheEntry> = {
            let guard = handle
                .summary_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.as_ref().map(|e| SummaryCacheEntry {
                captured_at: e.captured_at,
                ranges_completed: e.ranges_completed,
                state: e.state,
                summary: e.summary.clone(),
                walked_while_recovering: e.walked_while_recovering,
            })
        };

        // [#1806 / C1] Resolve the served summary AND the recovery state its walk ran under, so a
        // stale (pre-flip) cached `Some` can be told from a fresh (post-flip) one below.
        let (resolved, walked_while_recovering): (Option<WalletSummary<AccountUuid>>, bool) =
            match cached {
                None => {
                    // First call on this handle: walk synchronously and prime the cache with the
                    // walked Option in BOTH arms. [#1806] A None walk ("no balance data yet" on a
                    // fresh / just-imported wallet) is cached too, so later poll ticks serve that
                    // cached None instead of repeating this synchronous walk; the boundary/TTL
                    // refresh below then replaces it once the first scan commits real balances.
                    let path_bytes = db_path.as_os_str().as_bytes();
                    let db_data = unsafe {
                        wallet_db(
                            system_rng(),
                            path_bytes.as_ptr(),
                            path_bytes.len(),
                            NetworkParams::Standard(network),
                        )?
                    };
                    let policy = wallet::ConfirmationsPolicy::try_from(confirmations_policy)?;
                    let walked = db_data
                        .get_wallet_summary(policy)
                        .map_err(|e| anyhow!("Error while fetching wallet summary: {}", e))?;
                    let recovering_at = snap.is_recovering == 1;
                    *handle
                        .summary_cache
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some(SummaryCacheEntry {
                        captured_at: std::time::Instant::now(),
                        ranges_completed: snap.ranges_completed,
                        state: snap.state,
                        summary: walked.clone(),
                        walked_while_recovering: recovering_at,
                    });
                    (walked, recovering_at)
                }
                Some(entry) => {
                    let boundary_crossed = snap.ranges_completed != entry.ranges_completed
                        || snap.state != entry.state;
                    let idle_ttl_due =
                        snap.state != 1 && entry.captured_at.elapsed() >= SUMMARY_IDLE_TTL;
                    if (boundary_crossed || idle_ttl_due)
                        && !handle
                            .summary_refresh_inflight
                            .swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        let cache = std::sync::Arc::clone(&handle.summary_cache);
                        let inflight = std::sync::Arc::clone(&handle.summary_refresh_inflight);
                        let thread_db_path = db_path.clone();
                        let thread_policy = confirmations_policy;
                        let (ranges_at, state_at, recovering_at) =
                            (snap.ranges_completed, snap.state, snap.is_recovering == 1);
                        std::thread::spawn(move || {
                            let walk = || -> anyhow::Result<Option<WalletSummary<AccountUuid>>> {
                                let path_bytes = thread_db_path.as_os_str().as_bytes();
                                let db_data = unsafe {
                                    wallet_db(
                                        system_rng(),
                                        path_bytes.as_ptr(),
                                        path_bytes.len(),
                                        NetworkParams::Standard(network),
                                    )?
                                };
                                let policy = wallet::ConfirmationsPolicy::try_from(thread_policy)?;
                                let walked = db_data
                                    .get_wallet_summary(policy)
                                    .map_err(|e| anyhow!("summary refresh: {}", e))?;
                                Ok(walked)
                            };
                            // [#1806] Store the whole walked Option: a refresh that walks to None
                            // caches None (later ticks then serve that cached None). Only an Err
                            // leaves the cache untouched — a contended refresh must not clobber a
                            // good entry with nothing.
                            if let Ok(walked) = walk() {
                                *cache.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(SummaryCacheEntry {
                                        captured_at: std::time::Instant::now(),
                                        ranges_completed: ranges_at,
                                        state: state_at,
                                        summary: walked,
                                        walked_while_recovering: recovering_at,
                                    });
                            }
                            // Always clears — on the stored, walked-None, and Err paths alike.
                            inflight.store(false, std::sync::atomic::Ordering::SeqCst);
                        });
                    }
                    (entry.summary, entry.walked_while_recovering)
                }
            };

        // [#1806 / C1] Classify the resolved summary by presence + the recovery state its walk ran
        // under, then serve via the extracted, unit-tested [`serve_wallet_summary`]. A `Some` whose
        // walk started pre-flip is `StaleSome` — the hold must not release on it or serve it raw
        // (the cache lags the flip, so the first post-flip tick still holds the pre-flip `Some`).
        let upstream_kind = classify_upstream(resolved.is_some(), walked_while_recovering);
        // Heights of a real (Some) upstream summary — the hold reuses them so its synthesized
        // summary carries a real, ≥0 scanned height (the Swift bridge drops `< 0` as "no data").
        let resolved_heights: Option<(i32, i32)> = resolved
            .as_ref()
            .map(|s| {
                Ok::<_, SummaryHeightError>((
                    ffi_summary_height(s.chain_tip_height())?,
                    ffi_summary_height(s.fully_scanned_height())?,
                ))
            })
            .transpose()?;
        let is_recovering = snap.is_recovering == 1;

        let (latch_before, last_is_recovering, last_heights) = {
            let g = handle
                .post_flip_hold
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            (g.latch, g.last_is_recovering, g.last_heights)
        };
        // Synthesize from this tick's real heights when present, else the last-known ones.
        let hold_heights = resolved_heights.or(last_heights);
        let now = std::time::Instant::now();

        // NU6.3 active at the tip decides which pool the collapsed recovery net lands in.
        let ironwood_active = network
            .activation_height(NetworkUpgrade::Nu6_3)
            .is_some_and(|h| snap.chain_tip >= u64::from(u32::from(h)));

        let (latch_after, summary_ptr) = serve_wallet_summary(
            is_recovering,
            ironwood_active,
            upstream_kind,
            hold_heights,
            last_is_recovering,
            latch_before,
            now,
            POST_FLIP_HOLD_CAP,
            &db_path,
            &handle.recovery_nets_cache,
            || match resolved {
                Some(s) => ffi::WalletSummary::some(s),
                None => Ok(ffi::WalletSummary::none()),
            },
        )?;

        // Persist the latch, the observed recovery flag, and (from a real summary) the heights.
        {
            let mut g = handle
                .post_flip_hold
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            g.latch = latch_after;
            g.last_is_recovering = Some(is_recovering);
            if let Some(h) = resolved_heights {
                g.last_heights = Some(h);
            }
        }

        Ok(summary_ptr)
    });
    unwrap_exc_or_null(res)
}

/// Drains all queued Slipstream events into a caller-allocated buffer.
///
/// - `handle`: non-null pointer returned by [`zcashlc_slipstream_open`].
/// - `buf`: caller-allocated array of [`FfiSlipstreamEvent`]; must be valid for writes
///   for `buf_len` elements.
/// - `buf_len`: length of `buf` (maximum events to drain in this call).
///
/// Returns the number of events written (≤ `buf_len`). Events are drained atomically
/// — after this call returns, the drained events are removed from the internal ring.
///
/// # Safety
///
/// - `handle` must be a non-null pointer returned by [`zcashlc_slipstream_open`] that
///   has not previously been freed.
/// - `handle` must not be passed to two FFI calls at the same time.
/// - `buf` must be non-null and valid for writes for `buf_len` elements of
///   [`FfiSlipstreamEvent`], with alignment of `1`.
/// - `buf_len` must be no larger than `isize::MAX`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_drain_events(
    handle: *mut SlipstreamHandle,
    buf: *mut FfiSlipstreamEvent,
    buf_len: usize,
) -> usize {
    let handle = AssertUnwindSafe(handle);
    let buf = AssertUnwindSafe(buf);
    let res = catch_panic(|| {
        let handle = unsafe { handle.as_mut() }.ok_or_else(|| anyhow!("null handle"))?;
        let mut ring = handle
            .inner
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let to_copy = ring.len().min(buf_len);
        // Convert from the ffi_handle event type to the cbindgen-visible
        // FfiSlipstreamEvent (defined in this file). Both are repr(C); copy fields.
        let drained: Vec<FfiSlipstreamEvent> = ring
            .drain(..to_copy)
            .map(|e| FfiSlipstreamEvent {
                tag: e.tag,
                value: e.value,
            })
            .collect();
        // SAFETY: buf is valid for writes for buf_len elements (caller contract above).
        unsafe { std::ptr::copy_nonoverlapping(drained.as_ptr(), *buf, to_copy) };
        Ok(to_copy)
    });
    unwrap_exc_or(res, 0)
}

/// Frees a Slipstream handle.
///
/// Cancels any in-flight sync and drops the tokio runtime. After this call, `handle`
/// must not be used.
///
/// # Safety
///
/// - If `handle` is non-null, it must be a pointer returned by [`zcashlc_slipstream_open`]
///   that has not previously been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_slipstream_free(handle: *mut SlipstreamHandle) {
    if !handle.is_null() {
        // SAFETY: handle is non-null and was returned by zcashlc_slipstream_open (caller
        // contract). We take ownership here and drop it at end of scope.
        let mut h: Box<SlipstreamHandle> = unsafe { Box::from_raw(handle) };
        if let Some(startup) = &h.tor_startup {
            startup.cancel();
        }
        // Abort the in-flight task before dropping the runtime; dropping a Runtime with
        // live tasks causes a panic on some platforms.
        if let Some(task) = h.inner.task.take() {
            task.abort();
        }
        drop(h);
    }
}

#[cfg(test)]
mod post_flip_hold_tests {
    use super::{
        HoldLatch, POST_FLIP_HOLD_CAP, SummaryServe, UnminedSpendStatus, UpstreamKind,
        classify_upstream, decide_summary_serving, read_unmined_spend_accounts_conn,
    };
    use std::time::{Duration, Instant};

    /// `base + secs` — build a later instant without `Instant` subtraction (panic-free).
    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    // ── classify_upstream ──────────────────────────────────────────────────────────────────

    #[test]
    fn classify_none_is_none() {
        assert_eq!(classify_upstream(false, false), UpstreamKind::None);
        assert_eq!(classify_upstream(false, true), UpstreamKind::None);
    }

    #[test]
    fn classify_some_walked_recovering_is_stale() {
        assert_eq!(classify_upstream(true, true), UpstreamKind::StaleSome);
    }

    #[test]
    fn classify_some_walked_not_recovering_is_fresh() {
        assert_eq!(classify_upstream(true, false), UpstreamKind::FreshSome);
    }

    // ── decide_summary_serving: the post-restore hold state machine ────────────────────────

    #[test]
    fn recovering_always_overrides_and_leaves_latch_untouched() {
        let now = Instant::now();
        let (latch, serve) = decide_summary_serving(
            true,
            Some(true),
            UpstreamKind::FreshSome,
            true,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            now,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::RecoveringOverride);
        assert_eq!(latch, HoldLatch::Idle);
    }

    /// (a) None + engaged hold + gates pass → recovery values served, and it keeps holding
    /// across later ticks still inside the cap.
    #[test]
    fn none_with_engaged_hold_and_no_spend_serves_recovery() {
        let base = Instant::now();
        // Flip tick: recovering last tick, not now; prior override non-zero; upstream None.
        let (latch, serve) = decide_summary_serving(
            false,
            Some(true),
            UpstreamKind::None,
            true,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            base,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::HoldOverride);
        assert!(matches!(latch, HoldLatch::Engaged { .. }));

        // A later tick, still within the cap, keeps holding with the same flip_at.
        let (latch2, serve2) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            latch,
            at(base, 30),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve2, SummaryServe::HoldOverride);
        assert_eq!(latch2, latch);
    }

    /// C1 (pure): a STALE cached `Some` at the flip tick engages the hold and serves recovery —
    /// it must NOT be treated as the first post-flip truth (which would release + serve stale).
    #[test]
    fn stale_some_at_flip_engages_and_holds() {
        let base = Instant::now();
        let (latch, serve) = decide_summary_serving(
            false,
            Some(true),
            UpstreamKind::StaleSome,
            true,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            base,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::HoldOverride);
        assert!(matches!(latch, HoldLatch::Engaged { .. }));
    }

    /// C1 (pure): while engaged, a still-stale cached `Some` keeps holding and never releases.
    #[test]
    fn stale_some_while_engaged_keeps_holding() {
        let base = Instant::now();
        let engaged = HoldLatch::Engaged { flip_at: base };
        let (latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::StaleSome,
            false,
            UnminedSpendStatus::Absent,
            engaged,
            at(base, 30),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::HoldOverride);
        assert_eq!(latch, engaged);
    }

    /// A stale `Some` in a NON-hold latch state (never engaged) serves today's cache unchanged —
    /// the fix must not disturb non-hold serving paths.
    #[test]
    fn stale_some_in_idle_serves_upstream_unchanged() {
        let now = Instant::now();
        let (latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::StaleSome,
            false,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            now,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, HoldLatch::Idle);
    }

    /// (b) None + unmined outgoing spend → empty, and the latch is permanently released (no
    /// re-engage even once the spend later reads as absent within the cap).
    #[test]
    fn none_with_unmined_spend_serves_empty_and_releases_permanently() {
        let base = Instant::now();
        let engaged = HoldLatch::Engaged { flip_at: base };
        let (latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Present,
            engaged,
            at(base, 10),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, HoldLatch::Released);

        let (latch2, serve2) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            latch,
            at(base, 20),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve2, SummaryServe::Upstream);
        assert_eq!(latch2, HoldLatch::Released);
    }

    /// (c) The first FRESH post-flip `Some` releases the latch permanently: upstream truth wins
    /// thereafter, even a subsequent `None` within the cap does not resurrect the hold.
    #[test]
    fn fresh_upstream_some_releases_latch_permanently() {
        let base = Instant::now();
        let engaged = HoldLatch::Engaged { flip_at: base };
        let (latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::FreshSome,
            false,
            UnminedSpendStatus::Absent,
            engaged,
            at(base, 5),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, HoldLatch::Released);

        let (latch2, serve2) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            latch,
            at(base, 6),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve2, SummaryServe::Upstream);
        assert_eq!(latch2, HoldLatch::Released);
    }

    /// (d) Cap expired → empty.
    #[test]
    fn cap_expiry_serves_empty() {
        let base = Instant::now();
        let engaged = HoldLatch::Engaged { flip_at: base };
        let (_latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            engaged,
            at(base, 121),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
    }

    /// (e) None with NO prior flip (cold start) → empty; the hold never engages without the
    /// 1→0 flip precondition (neither a first-observation `None` nor a not-recovering last tick).
    #[test]
    fn cold_start_none_never_engages() {
        let now = Instant::now();
        let (latch, serve) = decide_summary_serving(
            false,
            None,
            UpstreamKind::None,
            true,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            now,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, HoldLatch::Idle);

        let (latch2, serve2) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            true,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            now,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve2, SummaryServe::Upstream);
        assert_eq!(latch2, HoldLatch::Idle);
    }

    /// (f) Flip observed but the recovery override was serving zero → the hold never engages.
    #[test]
    fn flip_with_zero_prior_override_never_engages() {
        let now = Instant::now();
        let (latch, serve) = decide_summary_serving(
            false,
            Some(true),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            HoldLatch::Idle,
            now,
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, HoldLatch::Idle);
    }

    /// An `Unknown` spend status (contended/failed query) suspends the hold for the tick WITHOUT
    /// releasing the latch, so a later successful `Absent` check resumes holding.
    #[test]
    fn unknown_spend_suspends_without_release_then_resumes() {
        let base = Instant::now();
        let engaged = HoldLatch::Engaged { flip_at: base };
        let (latch, serve) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Unknown,
            engaged,
            at(base, 10),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve, SummaryServe::Upstream);
        assert_eq!(latch, engaged);

        let (latch2, serve2) = decide_summary_serving(
            false,
            Some(false),
            UpstreamKind::None,
            false,
            UnminedSpendStatus::Absent,
            latch,
            at(base, 12),
            POST_FLIP_HOLD_CAP,
        );
        assert_eq!(serve2, SummaryServe::HoldOverride);
        assert!(matches!(latch2, HoldLatch::Engaged { .. }));
    }

    // ── read_unmined_spend_accounts_conn: the v_transactions safety-gate query ──────────────

    fn setup_v_transactions(conn: &rusqlite::Connection) {
        conn.execute_batch(
            "CREATE TABLE v_transactions (
                account_uuid BLOB,
                mined_height INTEGER,
                spent_note_count INTEGER,
                expired_unmined INTEGER
            );",
        )
        .unwrap();
    }

    fn uuid(n: u8) -> [u8; 16] {
        [n; 16]
    }

    fn insert_tx(
        conn: &rusqlite::Connection,
        acct: [u8; 16],
        mined: Option<i64>,
        spent: i64,
        expired: Option<i64>,
    ) {
        conn.execute(
            "INSERT INTO v_transactions (account_uuid, mined_height, spent_note_count, expired_unmined) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![acct.to_vec(), mined, spent, expired],
        )
        .unwrap();
    }

    #[test]
    fn unmined_unexpired_spend_is_detected() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), None, 1, Some(0));
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert_eq!(set, std::collections::HashSet::from([uuid(1)]));
    }

    #[test]
    fn mined_spend_is_ignored() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), Some(100), 1, Some(0));
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert!(set.is_empty());
    }

    #[test]
    fn unmined_receive_only_is_ignored() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), None, 0, Some(0));
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert!(set.is_empty());
    }

    #[test]
    fn expired_unmined_spend_is_ignored() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), None, 1, Some(1));
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert!(set.is_empty());
    }

    /// M1: a pending unmined spend whose tx has UNKNOWN expiry (`expired_unmined IS NULL`, e.g. an
    /// un-enhanced tx) is a hazard and must be detected — the `= 0` comparison silently dropped
    /// NULL rows, letting such a spend slip the gate.
    #[test]
    fn null_expiry_unmined_spend_is_detected() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), None, 1, None);
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert_eq!(set, std::collections::HashSet::from([uuid(1)]));
    }

    #[test]
    fn per_account_only_hazardous_accounts_returned() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        setup_v_transactions(&conn);
        insert_tx(&conn, uuid(1), None, 1, Some(0)); // acct1: unmined spend, unexpired → hazardous
        insert_tx(&conn, uuid(2), Some(50), 1, Some(0)); // acct2: mined → safe
        insert_tx(&conn, uuid(3), None, 0, Some(0)); // acct3: pure receive → safe
        let set = read_unmined_spend_accounts_conn(&conn).unwrap();
        assert_eq!(set, std::collections::HashSet::from([uuid(1)]));
    }
}

#[cfg(test)]
mod slipstream_anchor_retention_tests {
    use super::slipstream_anchor_retention_floor;
    use zcash_protocol::consensus::{Network, NetworkUpgrade, Parameters};
    use zcash_protocol::local_consensus::LocalNetwork;

    /// [B6] The slipstream engine's anchor-retention floor is the NU6.3 activation
    /// height — the exact floor upstream's own `put_blocks` caller passes — so every
    /// drawn boundary anchor a migration pre-signed against stays witnessable. The
    /// handle stores the plain [`Network`], so the floor is exercised on it directly.
    #[test]
    fn floor_is_nu63_activation_on_standard_networks() {
        for network in [Network::MainNetwork, Network::TestNetwork] {
            let expected = network
                .activation_height(NetworkUpgrade::Nu6_3)
                .map(u32::from);
            assert_eq!(slipstream_anchor_retention_floor(&network), expected);
            // The pin must define NU6.3 on both standard networks — a `None` here
            // would silently disable anchor retention and stall scheduled transfers.
            assert!(
                slipstream_anchor_retention_floor(&network).is_some(),
                "NU6.3 activation must be defined for {network:?}"
            );
        }
    }

    /// A network without NU6.3 has nothing to retain for: floor off (`None`),
    /// matching the engine's documented pre-B6 default behavior.
    #[test]
    fn floor_is_none_without_nu63() {
        let no_nu63 = LocalNetwork::new(&[]).expect("no step activates no upgrade");
        assert_eq!(slipstream_anchor_retention_floor(&no_nu63), None);
    }
}

/// Guards the engine-owned view names this crate and the Swift layer hard-code.
///
/// Both read paths fail SILENTLY by design — the recovery-balance read below falls back to
/// an empty map ("zeroes every balance — safe") and Swift's reconcile read swallows a missing
/// view as the legitimate non-engine case. So a view rename in the engine does not surface as
/// an error; it surfaces as zeroed balances and phantom transactions. That is precisely how
/// the pre-`ext_` names survived unnoticed once the engine's `ExtSchemaInit` migration renamed
/// them. These assertions turn the next such rename into a failing test naming the file to fix.
#[cfg(test)]
mod engine_schema_names_tests {
    /// The view `TransactionSQLDAO.unreconciledTxids()` reads from Swift. The engine exports
    /// this name, so bind to it rather than trusting our copy of the string.
    #[test]
    fn reconcile_view_name_matches_the_swift_query() {
        assert_eq!(
            slipstream_core::reconcile::RECONCILE_VIEW_NAME,
            "ext_slipstream_v_tx_reconciled",
            "the engine renamed the reconciliation view; update the query in \
             Sources/ZODLSwiftWalletSDK/DAO/TransactionDao.swift to match"
        );
    }

    /// The view `serve_wallet_summary` reads for recovery nets. The engine exports no name
    /// constant for it, so assert against the DDL it does export.
    #[test]
    fn recovery_balance_view_name_matches_our_query() {
        assert!(
            slipstream_core::reconcile::RECOVERY_BALANCE_VIEW_SQL
                .contains("ext_slipstream_v_recovery_balance"),
            "the engine renamed the recovery-balance view; update the query in \
             resolve_recovery_nets to match. Engine DDL: {}",
            slipstream_core::reconcile::RECOVERY_BALANCE_VIEW_SQL
        );
    }
}

/// The bundled wallet from before `zcash_client_sqlite`'s `full_account_ids` migration migrates
/// end to end through the FFI with the seed the Swift tests use. The wallet stores its UFVK at
/// ZIP 316 revision 0.
#[cfg(test)]
mod legacy_wallet_migration_tests {
    #[test]
    fn the_legacy_fixture_migrates_with_its_own_seed() {
        let src = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/Tests/TestUtils/Resources/darkside_data.db"
        );
        let dst = std::env::temp_dir().join(format!("legacy-ufvk-{}.db", std::process::id()));
        std::fs::copy(src, &dst).expect("the fixture copies");
        // `Environment.seedBytes` in `Tests/TestUtils/Tests+Utils.swift`.
        let seed = base64_seed();
        let path = dst.to_str().unwrap().as_bytes();
        let rc = unsafe {
            crate::zcashlc_init_data_database(
                path.as_ptr(),
                path.len(),
                seed.as_ptr(),
                seed.len(),
                crate::NETWORK_ID_MAINNET,
            )
        };
        let conn = rusqlite::Connection::open(&dst).unwrap();
        let columns: Vec<String> = conn
            .prepare("PRAGMA table_info(accounts)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let _ = std::fs::remove_file(&dst);
        assert_eq!(rc, 0, "the fixture's own seed must be accepted");
        assert!(
            columns.iter().any(|c| c == "id") && columns.iter().any(|c| c == "uuid"),
            "the accounts table must have been rebuilt by full_account_ids: {columns:?}"
        );
    }

    fn base64_seed() -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode("9VDVOZZZOWWHpZtq1Ebridp3Qeux5C+HwiRR0g7Oi7HgnMs8Gfln83+/Q1NnvClcaSwM4ADFL1uZHxypEWlWXg==")
            .unwrap()
    }
}

#[cfg(test)]
mod tor_http_body_limit_tests {
    #[test]
    fn a_body_within_the_limit_is_returned_whole() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let body = http_body_util::Full::new(bytes::Bytes::from_static(b"0123456789"));
        let out = rt
            .block_on(super::collect_body_limited(body, 10))
            .unwrap()
            .expect("exactly at the limit");
        assert_eq!(&out[..], b"0123456789");
    }

    #[test]
    fn a_body_over_the_limit_is_refused() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let body = http_body_util::Full::new(bytes::Bytes::from_static(b"0123456789"));
        let out = rt.block_on(super::collect_body_limited(body, 9)).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn an_error_status_bounds_the_body_at_64_kib_whatever_the_callers_limit() {
        let status = super::SeenStatus::default();
        status.see(&Ok(http::StatusCode::TOO_MANY_REQUESTS));
        assert_eq!(
            status.body_limit(usize::MAX),
            super::TOR_HTTP_MAX_ERROR_BODY_BYTES
        );
        assert_eq!(status.body_limit(10), super::TOR_HTTP_MAX_ERROR_BODY_BYTES);
        status.see(&Ok(http::StatusCode::SERVICE_UNAVAILABLE));
        assert_eq!(
            status.body_limit(1 << 20),
            super::TOR_HTTP_MAX_ERROR_BODY_BYTES
        );
    }

    #[test]
    fn a_success_status_or_none_keeps_the_callers_limit() {
        let status = super::SeenStatus::default();
        assert_eq!(status.body_limit(1 << 20), 1 << 20);
        status.see(&Ok(http::StatusCode::SERVICE_UNAVAILABLE));
        status.see(&Ok(http::StatusCode::OK));
        assert_eq!(
            status.body_limit(1 << 20),
            1 << 20,
            "the last status seen is the final one"
        );
    }

    #[test]
    fn an_error_page_past_64_kib_is_cut_and_kept_by_its_status() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let status = super::SeenStatus::default();
        status.see(&Ok(http::StatusCode::TOO_MANY_REQUESTS));
        let page = bytes::Bytes::from(vec![b'x'; super::TOR_HTTP_MAX_ERROR_BODY_BYTES + 1]);
        let body = rt
            .block_on(super::collect_body_limited(
                http_body_util::Full::new(page),
                status.body_limit(super::TOR_HTTP_MAX_RESPONSE_BYTES),
            ))
            .unwrap();
        assert!(body.is_none());
        let response = http::Response::builder()
            .status(http::StatusCode::TOO_MANY_REQUESTS)
            .body(body)
            .unwrap();
        let response = super::within_response_limit(response).unwrap();
        assert_eq!(response.status(), http::StatusCode::TOO_MANY_REQUESTS);
        assert!(response.body().is_empty());
    }
}

#[cfg(test)]
mod block_spacing_ffi_tests {
    use super::*;

    const TESTNET_NU7: u32 = 4_465_026;

    #[test]
    fn the_ffi_reports_the_testnet_nu7_boundary() {
        let (mut start, mut end, mut spacing) = (0u32, 0i64, 0u32);
        assert!(unsafe {
            zcashlc_pow_target_spacing_era(
                NETWORK_ID_TESTNET,
                TESTNET_NU7 - 1,
                &mut start,
                &mut end,
                &mut spacing,
            )
        });
        assert_eq!((start, end, spacing), (584_000, i64::from(TESTNET_NU7), 75));
        assert!(unsafe {
            zcashlc_pow_target_spacing_era(
                NETWORK_ID_TESTNET,
                TESTNET_NU7,
                &mut start,
                &mut end,
                &mut spacing,
            )
        });
        assert_eq!((start, end, spacing), (TESTNET_NU7, -1, 25));
        let mut seconds = 0i64;
        assert!(unsafe {
            zcashlc_target_seconds_between(
                NETWORK_ID_TESTNET,
                TESTNET_NU7 - 1,
                TESTNET_NU7,
                &mut seconds,
            )
        });
        assert_eq!(seconds, 25);
        assert!(unsafe {
            zcashlc_target_seconds_between(
                NETWORK_ID_TESTNET,
                TESTNET_NU7,
                TESTNET_NU7 - 2,
                &mut seconds,
            )
        });
        assert_eq!(seconds, -100);
        let mut height = 0u32;
        assert!(unsafe {
            zcashlc_height_after_target_seconds(
                NETWORK_ID_TESTNET,
                TESTNET_NU7 - 2,
                100,
                &mut height,
            )
        });
        assert_eq!(height, TESTNET_NU7);
        assert!(unsafe {
            zcashlc_height_after_target_seconds(
                NETWORK_ID_TESTNET,
                TESTNET_NU7 + 1,
                -50,
                &mut height,
            )
        });
        assert_eq!(height, TESTNET_NU7 - 1);
        let mut target = 0u32;
        assert!(unsafe {
            zcashlc_default_tx_target_height_for_expiry(
                NETWORK_ID_TESTNET,
                TESTNET_NU7 + 119,
                &mut target,
            )
        });
        assert_eq!(target, TESTNET_NU7 - 1);
        assert!(unsafe {
            zcashlc_default_tx_target_height_for_expiry(NETWORK_ID_MAINNET, 3_000_040, &mut target)
        });
        assert_eq!(target, 3_000_000);
    }

    #[test]
    fn a_registered_custom_network_answers_with_its_own_heights() {
        let _custom_network = lock_custom_network();
        zcashlc_set_custom_network(NETWORK_ID_REGTEST, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 300, -1);
        let (mut start, mut end, mut spacing) = (0u32, 0i64, 0u32);
        assert!(unsafe {
            zcashlc_pow_target_spacing_era(
                NETWORK_ID_REGTEST,
                299,
                &mut start,
                &mut end,
                &mut spacing,
            )
        });
        assert_eq!((start, end, spacing), (1, 300, 75));
        assert!(unsafe {
            zcashlc_pow_target_spacing_era(
                NETWORK_ID_REGTEST,
                300,
                &mut start,
                &mut end,
                &mut spacing,
            )
        });
        assert_eq!((start, end, spacing), (300, -1, 25));
    }

    #[test]
    fn an_unregistered_custom_network_is_an_error_and_writes_nothing() {
        let _custom_network = lock_custom_network();
        *CUSTOM_PARAMS.write().unwrap_or_else(|e| e.into_inner()) = None;
        let mut seconds = 7i64;
        assert!(!unsafe { zcashlc_target_seconds_between(NETWORK_ID_REGTEST, 1, 2, &mut seconds) });
        assert_eq!(seconds, 7);
    }

    #[test]
    fn a_null_output_pointer_or_unknown_network_is_an_error_not_a_crash() {
        assert!(!unsafe {
            zcashlc_height_after_target_seconds(NETWORK_ID_TESTNET, 1, 75, std::ptr::null_mut())
        });
        let (mut start, mut spacing) = (0u32, 0u32);
        assert!(!unsafe {
            zcashlc_pow_target_spacing_era(
                NETWORK_ID_TESTNET,
                1,
                &mut start,
                std::ptr::null_mut(),
                &mut spacing,
            )
        });
        assert_eq!((start, spacing), (0, 0));
        let mut target = 0u32;
        assert!(!unsafe { zcashlc_default_tx_target_height_for_expiry(7, 1_000, &mut target) });
    }
}

#[cfg(test)]
mod tor_http_stream_tests {
    use zcash_client_backend::tor::{
        Error,
        http::{HttpError, TimeoutPhase},
    };

    use super::{failed_before_sending, retry_if_unsent};

    #[test]
    fn only_a_failure_to_reach_the_server_is_tried_again() {
        assert!(failed_before_sending(&Error::Http(HttpError::Timeout(
            TimeoutPhase::Connect
        ))));
        assert!(failed_before_sending(&Error::Http(HttpError::Tls(
            std::io::Error::other("handshake")
        ))));
        assert!(!failed_before_sending(&Error::Http(HttpError::Timeout(
            TimeoutPhase::Request
        ))));
        assert!(!failed_before_sending(&Error::Http(HttpError::Timeout(
            TimeoutPhase::ResponseBody
        ))));
        assert!(!failed_before_sending(&Error::Http(HttpError::NonHttpUrl)));
    }

    #[test]
    fn a_request_sent_once_is_retried_only_when_unsent() {
        use zcash_client_backend::tor::http::Retry;

        assert!(matches!(
            retry_if_unsent(Err(&Error::Http(HttpError::Timeout(TimeoutPhase::Connect)))),
            Some(Retry::Isolated)
        ));
        assert!(matches!(
            retry_if_unsent(Err(&Error::Http(HttpError::Tls(std::io::Error::other(
                "handshake"
            ))))),
            Some(Retry::Isolated)
        ));
        for sent in [
            Error::Http(HttpError::Timeout(TimeoutPhase::Request)),
            Error::Http(HttpError::Timeout(TimeoutPhase::ResponseBody)),
            Error::Io(std::io::Error::other("broken pipe")),
        ] {
            assert!(retry_if_unsent(Err(&sent)).is_none());
        }
        for status in [
            http::StatusCode::OK,
            http::StatusCode::CONFLICT,
            http::StatusCode::BAD_GATEWAY,
            http::StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(retry_if_unsent(Ok(status)).is_none());
        }
    }

    #[test]
    fn streaming_tor_error_response_body_capped_at_64_kib() {
        use futures::StreamExt as _;
        use http_body::Frame;
        use http_body_util::BodyExt;
        use tor_rtcompat::Runtime as _;

        // Create a 429 response with a body larger than 64 KiB, emitted in 1 KiB chunks
        let total_size = super::TOR_HTTP_MAX_ERROR_BODY_BYTES + 1024;
        let chunk_size = 1024;
        let chunks: Vec<Result<bytes::Bytes, std::io::Error>> = (0..total_size)
            .step_by(chunk_size)
            .map(|i| {
                let remaining = total_size - i;
                let size = if remaining < chunk_size {
                    remaining
                } else {
                    chunk_size
                };
                Ok(bytes::Bytes::from(vec![b'x'; size]))
            })
            .collect();
        let stream = futures::stream::iter(chunks);
        let body = http_body_util::StreamBody::new(stream.map(|chunk| chunk.map(Frame::data)))
            .map_err(|_: std::io::Error| unreachable!("test chunks are all Ok"))
            .boxed_unsync();

        // Create a runtime with the timer driver (required for tokio::time::timeout)
        // The library installs the process-wide TLS provider before any Tor runtime exists.
        crate::ohttp_engine::install_tls_provider();
        let runtime = tor_rtcompat::PreferredRuntime::create().unwrap();

        let mut stream_box = Box::new(super::TorHttpStream {
            retry_not_before_ns: 0,
            runtime,
            status: 429,
            headers: http::HeaderMap::new(),
            body,
            read: 0,
            max_bytes: 257 * 1024 * 1024, // 257 MiB relay response limit
        });
        let stream_ptr: *mut super::TorHttpStream = &mut *stream_box;

        let mut state: u8 = 0;

        // Read via the FFI entry point until we hit END
        loop {
            let slice_ptr =
                unsafe { super::zcashlc_tor_http_stream_next(stream_ptr, 1000, &mut state) };
            assert!(!slice_ptr.is_null(), "stream read should not fail");

            if state == super::TOR_HTTP_STREAM_END {
                unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
                break;
            }
            unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
        }

        // Verify we read exactly 64 KiB (the cap), then got END with status preserved.
        // The stream's internal `read` field tracks total bytes read.
        assert_eq!(stream_box.read, super::TOR_HTTP_MAX_ERROR_BODY_BYTES);
        assert_eq!(stream_box.status, 429);

        // Don't free the stream (stream_box drops it)
    }

    #[test]
    fn streaming_tor_503_response_body_capped_at_64_kib() {
        use futures::StreamExt as _;
        use http_body::Frame;
        use http_body_util::BodyExt;
        use tor_rtcompat::Runtime as _;

        // Create a 503 response with a body larger than 64 KiB, emitted in 1 KiB chunks
        let total_size = super::TOR_HTTP_MAX_ERROR_BODY_BYTES + 2048;
        let chunk_size = 1024;
        let chunks: Vec<Result<bytes::Bytes, std::io::Error>> = (0..total_size)
            .step_by(chunk_size)
            .map(|i| {
                let remaining = total_size - i;
                let size = if remaining < chunk_size {
                    remaining
                } else {
                    chunk_size
                };
                Ok(bytes::Bytes::from(vec![b'y'; size]))
            })
            .collect();
        let stream = futures::stream::iter(chunks);
        let body = http_body_util::StreamBody::new(stream.map(|chunk| chunk.map(Frame::data)))
            .map_err(|_: std::io::Error| unreachable!("test chunks are all Ok"))
            .boxed_unsync();

        // Create a runtime with the timer driver (required for tokio::time::timeout)
        // The library installs the process-wide TLS provider before any Tor runtime exists.
        crate::ohttp_engine::install_tls_provider();
        let runtime = tor_rtcompat::PreferredRuntime::create().unwrap();

        let mut stream_box = Box::new(super::TorHttpStream {
            retry_not_before_ns: 0,
            runtime,
            status: 503,
            headers: http::HeaderMap::new(),
            body,
            read: 0,
            max_bytes: 257 * 1024 * 1024,
        });
        let stream_ptr: *mut super::TorHttpStream = &mut *stream_box;

        let mut state: u8 = 0;

        // Read via the FFI entry point until we hit END
        loop {
            let slice_ptr =
                unsafe { super::zcashlc_tor_http_stream_next(stream_ptr, 1000, &mut state) };
            assert!(!slice_ptr.is_null(), "stream read should not fail");

            if state == super::TOR_HTTP_STREAM_END {
                unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
                break;
            }
            unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
        }

        // Verify we read exactly 64 KiB (the cap), then got END with status preserved.
        // The stream's internal `read` field tracks total bytes read.
        assert_eq!(stream_box.read, super::TOR_HTTP_MAX_ERROR_BODY_BYTES);
        assert_eq!(stream_box.status, 503);

        // Don't free the stream (stream_box drops it)
    }

    /// A stream over an error body made of `frames` (bytes per frame) that then either ends or,
    /// with `pause`, stays open without sending anything more.
    fn error_stream(status: u16, frames: &[usize], pause: bool) -> Box<super::TorHttpStream> {
        use futures::StreamExt as _;
        use http_body::Frame;
        use http_body_util::BodyExt;
        use tor_rtcompat::Runtime as _;

        let chunks: Vec<Result<bytes::Bytes, std::io::Error>> = frames
            .iter()
            .map(|size| Ok(bytes::Bytes::from(vec![b'e'; *size])))
            .collect();
        let tail = if pause {
            futures::stream::pending().boxed()
        } else {
            futures::stream::empty().boxed()
        };
        let body = http_body_util::StreamBody::new(
            futures::stream::iter(chunks)
                .chain(tail)
                .map(|chunk| chunk.map(Frame::data)),
        )
        .map_err(|_: std::io::Error| unreachable!("test chunks are all Ok"))
        .boxed_unsync();

        // The library installs the process-wide TLS provider before any Tor runtime exists.
        crate::ohttp_engine::install_tls_provider();
        Box::new(super::TorHttpStream {
            retry_not_before_ns: 0,
            runtime: tor_rtcompat::PreferredRuntime::create().unwrap(),
            status,
            headers: http::HeaderMap::new(),
            body,
            read: 0,
            max_bytes: 257 * 1024 * 1024,
        })
    }

    /// Reads `stream` through `zcashlc_tor_http_stream_next` until END or `max_calls` calls, and
    /// returns the state and byte count of every call.
    fn drive(stream: &mut super::TorHttpStream, max_calls: usize) -> Vec<(u8, usize)> {
        let stream_ptr: *mut super::TorHttpStream = stream;
        let mut calls = Vec::new();
        for _ in 0..max_calls {
            let mut state: u8 = 0xff;
            let slice_ptr =
                unsafe { super::zcashlc_tor_http_stream_next(stream_ptr, 50, &mut state) };
            assert!(!slice_ptr.is_null(), "an error body read must not fail");
            let len = unsafe { (*slice_ptr).as_slice() }.len();
            unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
            calls.push((state, len));
            if state == super::TOR_HTTP_STREAM_END {
                break;
            }
        }
        calls
    }

    const CAP: usize = super::TOR_HTTP_MAX_ERROR_BODY_BYTES;
    const STATUSES: [u16; 4] = [400, 422, 429, 503];

    #[test]
    fn error_body_of_exactly_64_kib_then_a_pause_ends_at_the_cap() {
        assert_eq!(CAP, 65_536);
        for status in STATUSES {
            // One frame that fills the cap exactly, then the peer goes quiet.
            let mut stream = error_stream(status, &[CAP], true);
            let calls = drive(&mut stream, 8);
            assert_eq!(
                calls,
                vec![(super::TOR_HTTP_STREAM_END, CAP)],
                "status {status}: the bytes up to the cap come with END, no PENDING"
            );
            assert_eq!(stream.read, CAP);
            assert_eq!(stream.status, status);

            // A further read after END stays at END without awaiting the paused body.
            assert_eq!(
                drive(&mut stream, 1),
                vec![(super::TOR_HTTP_STREAM_END, 0)],
                "status {status}"
            );

            // The cap reached by the last of many frames ends just the same.
            let mut stream = error_stream(status, &[1024; 64], true);
            let calls = drive(&mut stream, 128);
            assert_eq!(calls.len(), 64, "status {status}: {calls:?}");
            assert_eq!(
                calls.last(),
                Some(&(super::TOR_HTTP_STREAM_END, 1024)),
                "status {status}"
            );
            assert!(
                calls
                    .iter()
                    .all(|(state, _)| *state != super::TOR_HTTP_STREAM_PENDING),
                "status {status}: no PENDING before END"
            );
            assert_eq!(stream.read, CAP);
        }
    }

    #[test]
    fn error_body_one_byte_short_of_64_kib_stays_open_until_it_ends() {
        for status in STATUSES {
            // Below the cap a paused body is still open: the caller's idle timeout bounds it.
            let mut stream = error_stream(status, &[CAP - 1], true);
            let calls = drive(&mut stream, 2);
            assert_eq!(
                calls,
                vec![
                    (super::TOR_HTTP_STREAM_DATA, CAP - 1),
                    (super::TOR_HTTP_STREAM_PENDING, 0)
                ],
                "status {status}"
            );
            assert_eq!(stream.read, CAP - 1);

            // The same body, ended by the peer, ends normally with all of it.
            let mut stream = error_stream(status, &[CAP - 1], false);
            let calls = drive(&mut stream, 4);
            assert_eq!(
                calls,
                vec![
                    (super::TOR_HTTP_STREAM_DATA, CAP - 1),
                    (super::TOR_HTTP_STREAM_END, 0)
                ],
                "status {status}"
            );
            assert_eq!(stream.read, CAP - 1);

            // One more byte, then a pause: the frame that reaches the cap ends the body.
            let mut stream = error_stream(status, &[CAP - 1, 1], true);
            let calls = drive(&mut stream, 4);
            assert_eq!(
                calls,
                vec![
                    (super::TOR_HTTP_STREAM_DATA, CAP - 1),
                    (super::TOR_HTTP_STREAM_END, 1)
                ],
                "status {status}"
            );
            assert_eq!(stream.read, CAP);
        }
    }

    #[test]
    fn error_body_one_byte_past_64_kib_then_a_pause_is_cut_at_the_cap() {
        for status in STATUSES {
            let mut stream = error_stream(status, &[CAP + 1], true);
            let calls = drive(&mut stream, 8);
            assert_eq!(
                calls,
                vec![(super::TOR_HTTP_STREAM_END, CAP)],
                "status {status}"
            );
            assert_eq!(stream.read, CAP);
            assert_eq!(stream.status, status);
        }
    }

    #[test]
    fn streaming_tor_success_body_past_the_ceiling_fails() {
        use futures::StreamExt as _;
        use http_body::Frame;
        use http_body_util::BodyExt;

        // A 200 whose body exceeds the caller's ceiling must fail the read (the 64 KiB
        // truncation is only for error statuses): 8 chunks of 1 KiB against a 4 KiB ceiling.
        let chunks: Vec<Result<bytes::Bytes, std::io::Error>> = (0..8)
            .map(|_| Ok(bytes::Bytes::from(vec![b'z'; 1024])))
            .collect();
        let body = http_body_util::StreamBody::new(
            futures::stream::iter(chunks).map(|chunk| chunk.map(Frame::data)),
        )
        .map_err(|_: std::io::Error| unreachable!("test chunks are all Ok"))
        .boxed_unsync();

        // The library installs the process-wide TLS provider before any Tor runtime exists.
        crate::ohttp_engine::install_tls_provider();
        let runtime = tor_rtcompat::PreferredRuntime::create().unwrap();
        let mut stream_box = Box::new(super::TorHttpStream {
            retry_not_before_ns: 0,
            runtime,
            status: 200,
            headers: http::HeaderMap::new(),
            body,
            read: 0,
            max_bytes: 4 * 1024,
        });
        let stream_ptr: *mut super::TorHttpStream = &mut *stream_box;
        let mut state: u8 = 0;

        let mut failed = false;
        for _ in 0..16 {
            let slice_ptr =
                unsafe { super::zcashlc_tor_http_stream_next(stream_ptr, 1000, &mut state) };
            if slice_ptr.is_null() {
                failed = true;
                break;
            }
            let ended = state == super::TOR_HTTP_STREAM_END;
            unsafe { crate::ffi::zcashlc_free_boxed_slice(slice_ptr) };
            assert!(
                !ended,
                "a success body past the ceiling must not end normally"
            );
        }
        assert!(failed, "the read past the ceiling must fail");
        assert_eq!(stream_box.read, 4 * 1024);
    }
}

#[cfg(test)]
mod explicit_expiry_height_tests {
    use super::explicit_expiry_height;
    use zcash_primitives::transaction::builder::{
        BLOSSOM_DEFAULT_TX_EXPIRY_DELTA, default_tx_expiry_delta,
    };
    use zcash_protocol::consensus::{BlockHeight, BranchId, Network};

    const MAINNET_NU7: u32 = 3_543_405;
    const TESTNET_NU7: u32 = 4_465_026;

    fn h(height: u32) -> BlockHeight {
        BlockHeight::from_u32(height)
    }

    #[test]
    fn before_nu7_the_builder_default_applies() {
        assert_eq!(
            explicit_expiry_height(&Network::MainNetwork, h(3_000_000), false),
            None
        );
        assert_eq!(
            explicit_expiry_height(&Network::MainNetwork, h(MAINNET_NU7 - 1), false),
            None
        );
        assert_eq!(
            explicit_expiry_height(&Network::TestNetwork, h(TESTNET_NU7 - 1), false),
            None
        );
    }

    #[test]
    fn from_nu7_a_transaction_expires_120_blocks_after_its_target() {
        assert_eq!(
            explicit_expiry_height(&Network::MainNetwork, h(MAINNET_NU7), false),
            Some(h(MAINNET_NU7 + 120))
        );
        assert_eq!(
            explicit_expiry_height(&Network::TestNetwork, h(TESTNET_NU7), false),
            Some(h(TESTNET_NU7 + 120))
        );
        assert_eq!(
            explicit_expiry_height(&Network::TestNetwork, h(TESTNET_NU7 + 1_000), false),
            Some(h(TESTNET_NU7 + 1_120))
        );
    }

    /// The explicit expiry repeats the builder's own default, which is what makes it redundant and
    /// what keeps a send unchanged if it goes: wherever the rule names a height, it is the one the
    /// builder would have chosen, and where it names none the builder's delta is the 40 blocks that
    /// apply from Blossom until NU7.
    #[test]
    fn the_explicit_expiry_is_the_builders_own_default() {
        for (network, nu7) in [
            (Network::MainNetwork, MAINNET_NU7),
            (Network::TestNetwork, TESTNET_NU7),
        ] {
            for target in [nu7 - 1, nu7, nu7 + 1, nu7 + 1_000].map(h) {
                let builder_delta = default_tx_expiry_delta(BranchId::for_height(&network, target));
                match explicit_expiry_height(&network, target, false) {
                    Some(expiry) => {
                        assert_eq!(expiry, target + builder_delta, "{network:?} at {target}")
                    }
                    None => assert_eq!(
                        builder_delta, BLOSSOM_DEFAULT_TX_EXPIRY_DELTA,
                        "{network:?} at {target}"
                    ),
                }
            }
        }
    }

    /// librustzcash refuses an explicit expiry on a canonical crossing
    /// (`ExpiryHeightConflictsWithCanonicalCrossing`), so the send would fail.
    #[test]
    fn a_canonical_crossing_keeps_its_zip_318_expiry() {
        assert_eq!(
            explicit_expiry_height(&Network::TestNetwork, h(TESTNET_NU7 + 1_000), true),
            None
        );
        assert_eq!(
            explicit_expiry_height(&Network::MainNetwork, h(3_000_000), true),
            None
        );
    }
}

#[cfg(test)]
mod tip_fresh_stop_window_tests {
    use super::{TIP_FRESH_STOP_WINDOW_WITHOUT_TIP, tip_fresh_stop_window};
    use std::time::Duration;
    use zcash_protocol::consensus::Network;

    const TESTNET_NU7: u64 = 4_465_026;

    #[test]
    fn the_window_follows_the_spacing_of_the_next_block() {
        assert_eq!(
            tip_fresh_stop_window(&Network::MainNetwork, 3_000_000),
            Duration::from_secs(120)
        );
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, TESTNET_NU7 - 2),
            Duration::from_secs(120)
        );
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, TESTNET_NU7 - 1),
            Duration::from_secs(40)
        );
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, TESTNET_NU7 + 10_000),
            Duration::from_secs(40)
        );
    }

    #[test]
    fn a_handle_that_knows_no_tip_keeps_120_seconds() {
        assert_eq!(TIP_FRESH_STOP_WINDOW_WITHOUT_TIP, Duration::from_secs(120));
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, 0),
            TIP_FRESH_STOP_WINDOW_WITHOUT_TIP
        );
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, u64::from(u32::MAX) + 1),
            TIP_FRESH_STOP_WINDOW_WITHOUT_TIP
        );
    }

    /// `BlockHeight` addition saturates, so the highest tip a `u32` holds still resolves to the
    /// spacing of its saturated successor instead of overflowing.
    #[test]
    fn the_highest_representable_tip_does_not_overflow() {
        assert_eq!(
            tip_fresh_stop_window(&Network::TestNetwork, u64::from(u32::MAX)),
            Duration::from_secs(40)
        );
    }
}

#[cfg(test)]
mod single_use_taddr_timing_tests {
    use super::{single_use_taddr_check_offset_seconds, single_use_taddr_exposure_depth};
    use zcash_protocol::consensus::{BlockHeight, Network};

    const TESTNET_NU7: u32 = 4_465_026;

    fn h(height: u32) -> BlockHeight {
        BlockHeight::from_u32(height)
    }

    #[test]
    fn the_look_back_is_one_day_of_target_time() {
        assert_eq!(
            single_use_taddr_exposure_depth(&Network::MainNetwork, h(3_000_000)),
            1_152
        );
        assert_eq!(
            single_use_taddr_exposure_depth(&Network::TestNetwork, h(TESTNET_NU7 - 1)),
            1_152
        );
        assert_eq!(
            single_use_taddr_exposure_depth(&Network::TestNetwork, h(TESTNET_NU7 + 5_000)),
            3_456
        );
        // 1,001 blocks of 25 s and 818 of 75 s fill 86,375 of the 86,400 s.
        assert_eq!(
            single_use_taddr_exposure_depth(&Network::TestNetwork, h(TESTNET_NU7 + 1_000)),
            1_819
        );
        assert_eq!(
            single_use_taddr_exposure_depth(&Network::MainNetwork, h(100)),
            100
        );
    }

    /// log2(10) blocks: 249 s at 75-second blocks, 83 s at 25-second ones.
    #[test]
    fn the_recheck_delay_uses_the_spacing_of_the_next_block() {
        let offset_blocks = 10f64.log2();
        assert_eq!(
            single_use_taddr_check_offset_seconds(
                &Network::MainNetwork,
                h(3_000_000),
                offset_blocks
            ),
            249
        );
        assert_eq!(
            single_use_taddr_check_offset_seconds(
                &Network::TestNetwork,
                h(TESTNET_NU7 - 2),
                offset_blocks
            ),
            249
        );
        assert_eq!(
            single_use_taddr_check_offset_seconds(
                &Network::TestNetwork,
                h(TESTNET_NU7 - 1),
                offset_blocks
            ),
            83
        );
    }
}

#[cfg(test)]
mod ohttp_single_use_taddr_timing_tests {
    use super::*;

    const TESTNET_NU7: u32 = 4_465_026;

    struct Wallet {
        _dir: tempfile::TempDir,
        path: String,
        account: [u8; 16],
        address: TransparentAddress,
        network_id: u32,
    }

    impl Wallet {
        fn new(network_id: u32, exposed_at: u32, tip: u32) -> Self {
            let (dir, path, account) = crate::test_support::temp_wallet_db_with_account(network_id);
            let account = Uuid::parse_str(&account).unwrap().into_bytes();
            let network = parse_network(network_id).unwrap();
            let mut db = WalletDb::for_path(&path, network, SystemClock, system_rng()).unwrap();
            db.update_chain_tip(BlockHeight::from_u32(exposed_at))
                .unwrap();
            let account_id = account_uuid_from_bytes(account.as_ptr()).unwrap();
            // The deposit comes from outside the wallet, so no expiry is known and the
            // reservation is never released.
            let address = db
                .reserve_next_n_ephemeral_addresses(account_id, 1, TransactionExpiry::NEVER)
                .unwrap()[0]
                .0;
            db.schedule_next_check(&TransparentReceiver::from(address), 0)
                .unwrap();
            db.update_chain_tip(BlockHeight::from_u32(tip)).unwrap();
            Self {
                _dir: dir,
                path,
                account,
                address,
                network_id,
            }
        }

        fn assert_due(&self, exposed_at: u32, tip: u32, expected_due: bool) {
            let result = unsafe {
                zcashlc_single_use_taddr_to_check(
                    self.path.as_ptr(),
                    self.path.len(),
                    self.network_id,
                    self.account.as_ptr(),
                )
            };
            assert!(!result.is_null(), "the OHTTP wallet check must succeed");
            match unsafe { &*result } {
                ffi::TransparentAddressCheck::Due {
                    address,
                    start_height,
                    end_height,
                } => {
                    assert!(
                        expected_due,
                        "an address outside one day must not be selected"
                    );
                    assert_eq!(*start_height, exposed_at);
                    assert_eq!(*end_height, tip + 1);
                    let expected = self
                        .address
                        .encode(&parse_network(self.network_id).unwrap());
                    assert_eq!(
                        unsafe { CStr::from_ptr(*address) }.to_str().unwrap(),
                        expected
                    );
                }
                ffi::TransparentAddressCheck::None => {
                    assert!(
                        !expected_due,
                        "an address exposed within one day must still be checked"
                    );
                }
            }
            unsafe { ffi::zcashlc_free_transparent_address_check(result) };
        }
    }

    fn assert_look_back(network_id: u32, tip: u32, expected_depth: u32) {
        for (age, due) in [(expected_depth - 1, true), (expected_depth + 1, false)] {
            let exposed_at = tip - age;
            Wallet::new(network_id, exposed_at, tip).assert_due(exposed_at, tip, due);
        }
    }

    #[test]
    fn ohttp_ffi_look_back_before_nu7_covers_1152_blocks() {
        assert_look_back(NETWORK_ID_TESTNET, TESTNET_NU7 - 2, 1_152);
    }

    #[test]
    fn ohttp_ffi_look_back_across_nu7_covers_the_full_day() {
        assert_look_back(NETWORK_ID_TESTNET, TESTNET_NU7 + 1_000, 1_819);
    }

    #[test]
    fn ohttp_ffi_look_back_after_nu7_covers_3456_blocks() {
        assert_look_back(NETWORK_ID_TESTNET, TESTNET_NU7 + 5_000, 3_456);
    }

    #[test]
    fn ohttp_ffi_look_back_uses_custom_nu7_activation() {
        let _custom = lock_custom_network();
        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_TESTNET,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                100,
                4_500_000,
                -1,
            ),
            CUSTOM_NETWORK_REGISTERED
        );
        assert_look_back(NETWORK_ID_REGTEST, 4_500_000 - 2, 1_152);
        assert_look_back(NETWORK_ID_REGTEST, 4_500_000 + 1_000, 1_819);
        assert_look_back(NETWORK_ID_REGTEST, 4_500_000 + 5_000, 3_456);
    }

    #[derive(Clone, Copy)]
    struct FixedClock(SystemTime);

    impl zcash_client_sqlite::util::Clock for FixedClock {
        fn now(&self) -> SystemTime {
            self.0
        }
    }

    fn assert_schedule(network_id: u32, tip: u32, expected_interval: u32) {
        use rand::{SeedableRng, rngs::StdRng};
        use std::time::Duration;
        let fixture = Wallet::new(network_id, tip - 10, tip);
        let network = parse_network(network_id).unwrap();
        let account = account_uuid_from_bytes(fixture.account.as_ptr()).unwrap();
        // Use the real backend's jitter with a literal, hand-derived interval as the oracle.
        // Its old timestamp also ensures the production call replaces, rather than caps, it.
        let epoch = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut reference = WalletDb::for_path(
            &fixture.path,
            network,
            FixedClock(epoch),
            StdRng::seed_from_u64(42),
        )
        .unwrap();
        let sampled_delay = reference
            .schedule_next_check(
                &TransparentReceiver::from(fixture.address),
                expected_interval,
            )
            .unwrap()
            .unwrap()
            .duration_since(epoch)
            .unwrap();
        assert!(sampled_delay > Duration::ZERO);
        drop(reference);

        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let address = CString::new(fixture.address.encode(&network)).unwrap();
        assert!(
            unsafe {
                schedule_single_use_taddr_check_with_rng(
                    StdRng::seed_from_u64(42),
                    fixture.path.as_ptr(),
                    fixture.path.len(),
                    network_id,
                    fixture.account.as_ptr(),
                    address.as_ptr(),
                )
            }
            .unwrap()
        );
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let db = WalletDb::for_path(&fixture.path, network, SystemClock, system_rng()).unwrap();
        let scheduled = db
            .get_transparent_address_metadata(account, &TransparentReceiver::from(fixture.address))
            .unwrap()
            .unwrap()
            .next_check_time()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(
            scheduled >= before + sampled_delay.as_secs(),
            "tip {tip}: delay too short"
        );
        assert!(
            scheduled <= after + sampled_delay.as_secs(),
            "tip {tip}: wrong spacing delayed the recheck"
        );
        drop(db);

        // Exercise the exported wrapper too; it delegates this same wallet operation with system entropy.
        assert!(unsafe {
            zcashlc_schedule_single_use_taddr_check(
                fixture.path.as_ptr(),
                fixture.path.len(),
                network_id,
                fixture.account.as_ptr(),
                address.as_ptr(),
            )
        });
    }

    #[test]
    fn ohttp_wallet_recheck_before_nu7_uses_75_second_blocks() {
        assert_schedule(NETWORK_ID_TESTNET, TESTNET_NU7 - 2, 249);
    }

    #[test]
    fn ohttp_wallet_recheck_at_nu7_uses_the_next_blocks_25_second_spacing() {
        assert_schedule(NETWORK_ID_TESTNET, TESTNET_NU7 - 1, 83);
    }

    #[test]
    fn ohttp_wallet_recheck_after_nu7_uses_25_second_blocks() {
        assert_schedule(NETWORK_ID_TESTNET, TESTNET_NU7 + 5_000, 83);
    }

    #[test]
    fn ohttp_wallet_recheck_uses_custom_nu7_activation() {
        let _custom = lock_custom_network();
        assert_eq!(
            zcashlc_set_custom_network(
                NETWORK_ID_TESTNET,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                1,
                100,
                4_500_000,
                -1,
            ),
            CUSTOM_NETWORK_REGISTERED
        );
        assert_schedule(NETWORK_ID_REGTEST, 4_500_000 - 2, 249);
        assert_schedule(NETWORK_ID_REGTEST, 4_500_000 - 1, 83);
        assert_schedule(NETWORK_ID_REGTEST, 4_500_000 + 5_000, 83);
    }
}

#[cfg(test)]
mod ohttp_health_tests;

#[cfg(test)]
mod tor_startup_ffi_tests {
    use super::*;
    use std::{ptr, sync::Arc, time::Duration};

    thread_local! {
        static ADMISSION_COMMIT_GATE: std::cell::RefCell<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn before_admission_commit() {
        ADMISSION_COMMIT_GATE.with(|gate| {
            if let Some((paused, resume)) = gate.borrow_mut().take() {
                paused.send(()).unwrap();
                resume.recv().unwrap();
            }
        });
    }

    #[test]
    fn tor_startup_cancel_before_failure_commit_remains_terminal() {
        let startup = zcashlc_slipstream_tor_startup_begin_v1(19, 60_000);
        let (paused, decision_paused) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let startup_ref = unsafe { &*startup };
            let failure = scope.spawn(move || {
                ADMISSION_COMMIT_GATE.with(|gate| *gate.borrow_mut() = Some((paused, resumed)));
                startup_ref.fail_admission();
            });
            decision_paused
                .recv_timeout(Duration::from_secs(1))
                .unwrap();
            unsafe {
                zcashlc_slipstream_tor_startup_cancel_v1(startup);
            }
            assert_eq!(
                unsafe { zcashlc_slipstream_tor_startup_snapshot_v1(startup) }.status,
                4
            );
            resume.send(()).unwrap();
            failure.join().unwrap();
        });
        let snapshot = unsafe { zcashlc_slipstream_tor_startup_snapshot_v1(startup) };
        unsafe {
            zcashlc_slipstream_tor_startup_free_v1(startup);
        }
        assert_eq!((snapshot.generation, snapshot.status), (19, 4));
    }

    fn open() -> (tempfile::TempDir, *mut SlipstreamHandle) {
        let (dir, db) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
        let host = b"127.0.0.1";
        let handle = unsafe {
            zcashlc_slipstream_open(
                db.as_ptr(),
                db.len(),
                host.as_ptr(),
                host.len(),
                9,
                false,
                NETWORK_ID_TESTNET,
                0,
            )
        };
        assert!(!handle.is_null());
        (dir, handle)
    }

    fn wait_until_startup_deadline(startup: *const FfiSlipstreamTorStartupV1) {
        let deadline = unsafe { &*startup }.control.deadline().into_std();
        std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
        assert!(std::time::Instant::now() >= deadline);
    }

    #[test]
    fn tor_startup_zero_budget_timeout_remains_terminal_after_cancel() {
        unsafe {
            let startup = zcashlc_slipstream_tor_startup_begin_v1(20, 0);
            let observed = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            assert_eq!((observed.generation, observed.status), (20, 3));
            zcashlc_slipstream_tor_startup_cancel_v1(startup);
            let retained = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            zcashlc_slipstream_tor_startup_free_v1(startup);
            assert_eq!((retained.generation, retained.status), (20, 3));
        }
    }

    #[test]
    fn tor_startup_delayed_admission_timeout_survives_failure_and_cleanup() {
        let (_dir, handle) = open();
        let path = b"/unused";
        unsafe {
            let startup = zcashlc_slipstream_tor_startup_begin_v1(21, 1);
            wait_until_startup_deadline(startup);
            assert!(!zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                startup
            ));
            assert_eq!(zcashlc_slipstream_snapshot(handle).state, 0);
            let observed = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            assert_eq!((observed.generation, observed.status), (21, 3));
            zcashlc_slipstream_tor_startup_cancel_v1(startup);
            zcashlc_slipstream_stop(handle);
            zcashlc_slipstream_free(handle);
            let retained = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            zcashlc_slipstream_tor_startup_free_v1(startup);
            assert_eq!((retained.generation, retained.status), (21, 3));
        }
    }

    #[test]
    fn tor_startup_quiescence_timeout_survives_cancel_stop_and_free() {
        struct BlockDrop(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        impl Drop for BlockDrop {
            fn drop(&mut self) {
                self.0.send(()).unwrap();
                self.1.recv().unwrap();
            }
        }
        let (_dir, handle) = open();
        let (entered, worker_entered) = std::sync::mpsc::channel();
        let (unwinding, worker_unwinding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        unsafe {
            (*handle).inner.task = Some(
                (*handle)
                    .inner
                    .runtime
                    .spawn(async move {
                        let _guard = BlockDrop(unwinding, released);
                        entered.send(()).unwrap();
                        std::future::pending::<()>().await;
                    })
                    .abort_handle(),
            );
            worker_entered.recv_timeout(Duration::from_secs(1)).unwrap();
            let startup = zcashlc_slipstream_tor_startup_begin_v1(22, 1_000);
            let handle_address = handle as usize;
            let startup_address = startup as usize;
            let start = std::thread::spawn(move || {
                let path = b"/unused";
                zcashlc_slipstream_start_v2(
                    handle_address as *mut SlipstreamHandle,
                    ptr::null(),
                    0,
                    0,
                    path.as_ptr(),
                    path.len(),
                    startup_address as *const FfiSlipstreamTorStartupV1,
                )
            });
            worker_unwinding
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            wait_until_startup_deadline(startup);
            // Start still owns the handle: observe only its separate capability.
            let observed = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            release.send(()).unwrap();
            assert!(!start.join().unwrap());
            assert!((*handle).inner.task.is_none());
            zcashlc_slipstream_stop(handle);
            let stopped = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            zcashlc_slipstream_free(handle);
            zcashlc_slipstream_tor_startup_cancel_v1(startup);
            let retained = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            zcashlc_slipstream_tor_startup_free_v1(startup);
            assert_eq!((observed.generation, observed.status), (22, 3));
            assert_eq!((stopped.generation, stopped.status), (22, 3));
            assert_eq!((retained.generation, retained.status), (22, 3));
        }
    }

    #[test]
    fn tor_startup_admission_failure_remains_terminal_after_cancel() {
        let (_dir, handle) = open();
        let path = b"/unused";
        let ufvk = b"invalid viewing key";
        unsafe {
            let startup = zcashlc_slipstream_tor_startup_begin_v1(17, 60_000);
            assert!(!zcashlc_slipstream_start_v2(
                handle,
                ufvk.as_ptr(),
                ufvk.len(),
                0,
                path.as_ptr(),
                path.len(),
                startup
            ));
            assert_eq!(
                zcashlc_slipstream_tor_startup_snapshot_v1(startup).status,
                2
            );
            zcashlc_slipstream_tor_startup_cancel_v1(startup);
            let snapshot = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
            assert_eq!((snapshot.generation, snapshot.status), (17, 2));
            zcashlc_slipstream_tor_startup_free_v1(startup);
            zcashlc_slipstream_free(handle);
        }
    }

    #[test]
    fn tor_startup_cancel_during_exclusive_quiescence_never_launches_worker() {
        struct BlockDrop(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
        impl Drop for BlockDrop {
            fn drop(&mut self) {
                self.0.send(()).unwrap();
                self.1.recv().unwrap();
            }
        }
        let (_dir, handle) = open();
        let (entered, worker_entered) = std::sync::mpsc::channel();
        let (unwinding, worker_unwinding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        unsafe {
            (*handle).inner.task = Some(
                (*handle)
                    .inner
                    .runtime
                    .spawn(async move {
                        let _guard = BlockDrop(unwinding, released);
                        entered.send(()).unwrap();
                        std::future::pending::<()>().await;
                    })
                    .abort_handle(),
            );
            worker_entered.recv_timeout(Duration::from_secs(1)).unwrap();
            let startup = zcashlc_slipstream_tor_startup_begin_v1(18, 60_000);
            let handle_address = handle as usize;
            let startup_address = startup as usize;
            let start = std::thread::spawn(move || {
                let path = b"/unused";
                zcashlc_slipstream_start_v2(
                    handle_address as *mut SlipstreamHandle,
                    ptr::null(),
                    0,
                    0,
                    path.as_ptr(),
                    path.len(),
                    startup_address as *const FfiSlipstreamTorStartupV1,
                )
            });
            worker_unwinding
                .recv_timeout(Duration::from_secs(1))
                .unwrap();
            // Only the independent capability is touched while start owns the handle.
            zcashlc_slipstream_tor_startup_cancel_v1(startup);
            assert_eq!(
                zcashlc_slipstream_tor_startup_snapshot_v1(startup).status,
                4
            );
            release.send(()).unwrap();
            assert!(!start.join().unwrap());
            assert!((*handle).inner.task.is_none());
            zcashlc_slipstream_tor_startup_free_v1(startup);
            zcashlc_slipstream_free(handle);
        }
    }

    #[test]
    fn tor_startup_ffi_expired_http_job_has_owned_timeout() {
        let path = b"/unused";
        unsafe {
            let job = zcashlc_tor_startup_begin_v1(path.as_ptr(), path.len(), 0);
            assert!(!job.is_null());
            assert_eq!(zcashlc_tor_startup_wait_v1(job), 3);
            let result = zcashlc_tor_startup_take_v1(job);
            assert_eq!(result.status, 3);
            assert!(result.runtime.is_null());
            zcashlc_tor_startup_free_v1(job);
        }
    }

    #[test]
    fn tor_startup_expired_and_cancelled_capability_do_not_disturb_handle() {
        let (_dir, handle) = open();
        let path = b"/unused";
        unsafe {
            for cancel in [false, true] {
                let startup =
                    zcashlc_slipstream_tor_startup_begin_v1(7, if cancel { 60_000 } else { 0 });
                if cancel {
                    zcashlc_slipstream_tor_startup_cancel_v1(startup);
                }
                assert!(!zcashlc_slipstream_start_v2(
                    handle,
                    ptr::null(),
                    0,
                    0,
                    path.as_ptr(),
                    path.len(),
                    startup
                ));
                assert_eq!(zcashlc_slipstream_snapshot(handle).state, 0);
                let snapshot = zcashlc_slipstream_tor_startup_snapshot_v1(startup);
                assert_eq!(snapshot.generation, 7);
                assert_eq!(snapshot.status, if cancel { 4 } else { 3 });
                zcashlc_slipstream_tor_startup_free_v1(startup);
            }
            zcashlc_slipstream_free(handle);
        }
    }

    #[test]
    fn tor_startup_native_boundary_cancel_wakes_pass_lock_wait_and_retains_generation() {
        let (_dir, handle) = open();
        let path = b"/unused";
        unsafe {
            let pass_lock = Arc::clone(&(*handle).inner.pass_lock);
            let guard = pass_lock.blocking_lock();
            let old = zcashlc_slipstream_tor_startup_begin_v1(8, 60_000);
            assert!(zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                old
            ));
            zcashlc_slipstream_tor_startup_cancel_v1(old);
            let control = (*old).control.clone();
            let result = (*handle).inner.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), control.wait_for_terminal())
                    .await
                    .unwrap()
            });
            (*handle).inner.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), async {
                    while !(*handle).inner.task.as_ref().unwrap().is_finished() {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .unwrap();
            });
            assert_eq!(result.phase, slipstream_core::TorStartupPhase::Cancelled);
            assert_eq!(result.generation, 8);
            drop(guard);
            let new = zcashlc_slipstream_tor_startup_begin_v1(9, 60_000);
            assert!(zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                new
            ));
            let active_task = (*handle).inner.task.as_ref().unwrap().id();
            assert!(!zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                new
            ));
            assert_eq!((*handle).inner.task.as_ref().unwrap().id(), active_task);
            let stale = zcashlc_slipstream_tor_startup_begin_v1(8, 60_000);
            assert!(!zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                stale
            ));
            assert_eq!((*handle).inner.task.as_ref().unwrap().id(), active_task);
            zcashlc_slipstream_tor_startup_free_v1(stale);
            assert!(!zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                old
            ));
            assert_eq!(
                zcashlc_slipstream_tor_startup_snapshot_v1(new).generation,
                9
            );
            zcashlc_slipstream_stop(handle);
            assert_eq!(zcashlc_slipstream_tor_startup_snapshot_v1(new).status, 4);
            zcashlc_slipstream_tor_startup_free_v1(old);
            zcashlc_slipstream_tor_startup_free_v1(new);
            zcashlc_slipstream_free(handle);
        }
    }

    #[test]
    fn tor_startup_native_boundary_timeout_bounds_pass_lock_wait_and_legacy_start_still_works() {
        let (_dir, handle) = open();
        let path = b"/unused";
        unsafe {
            let pass_lock = Arc::clone(&(*handle).inner.pass_lock);
            let guard = pass_lock.blocking_lock();
            let startup = zcashlc_slipstream_tor_startup_begin_v1(10, 100);
            assert!(zcashlc_slipstream_start_v2(
                handle,
                ptr::null(),
                0,
                0,
                path.as_ptr(),
                path.len(),
                startup
            ));
            let control = (*startup).control.clone();
            let result = (*handle).inner.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), control.wait_for_terminal())
                    .await
                    .unwrap()
            });
            (*handle).inner.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(1), async {
                    while !(*handle).inner.task.as_ref().unwrap().is_finished() {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .unwrap();
            });
            assert_eq!(result.phase, slipstream_core::TorStartupPhase::TimedOut);
            assert_eq!(
                zcashlc_slipstream_tor_startup_snapshot_v1(startup).status,
                3
            );
            drop(guard);
            zcashlc_slipstream_stop(handle);
            assert!(zcashlc_slipstream_start(
                handle,
                ptr::null(),
                0,
                0,
                ptr::null(),
                0
            ));
            zcashlc_slipstream_stop(handle);
            zcashlc_slipstream_tor_startup_free_v1(startup);
            zcashlc_slipstream_free(handle);
        }
    }
}

#[cfg(test)]
mod slipstream_runtime_stack_tests {
    use super::*;
    use std::{
        net::TcpListener,
        ptr,
        time::{Duration, Instant},
    };

    /// A session started without Tor dials its server in its first poll, which runs on one of the
    /// handle runtime's threads and reaches the deepest stack the session uses before its first
    /// await. A connection arriving at the listener proves that thread's stack held it.
    #[test]
    fn a_direct_session_dials_its_server_within_the_runtime_thread_stack() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (_dir, db) = crate::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
        let host = b"127.0.0.1";
        unsafe {
            let handle = zcashlc_slipstream_open(
                db.as_ptr(),
                db.len(),
                host.as_ptr(),
                host.len(),
                port,
                false,
                NETWORK_ID_TESTNET,
                0,
            );
            assert!(!handle.is_null());
            assert!(zcashlc_slipstream_start(
                handle,
                ptr::null(),
                0,
                0,
                ptr::null(),
                0
            ));
            // Generous, because a loaded machine may run the session's first poll late.
            let deadline = Instant::now() + Duration::from_secs(60);
            let dialled = loop {
                match listener.accept() {
                    Ok(_) => break true,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break false,
                }
            };
            zcashlc_slipstream_stop(handle);
            zcashlc_slipstream_free(handle);
            assert!(dialled, "the session never dialled its server");
        }
    }
}
