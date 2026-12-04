//! Wallet-database opener handed to `zcash_voting` so the crate can read the host wallet.
//!
//! Wallet database handles are not `Send`, so the crate's delegation pipeline opens one
//! per stage on the thread that needs it instead of holding one across stages.
//! [`SdkWalletDbOpener`] is how it opens this SDK's: by path, parameterized by
//! [`crate::NetworkParams`] so a custom-parameter chain resolves its consensus parameters
//! the same way every other `zcashlc_*` entry point does, and with the same connection
//! setup the FFI gives its own wallet handles, lock wait included.
//!
//! The crate's own `SqliteWalletDbOpener` is not usable here: it is parameterized by
//! `zcash_voting::Network`, which has no custom-parameter arm, and it wraps a bare
//! connection without the SQLite array module the wallet's queries bind list parameters
//! through.

use zcash_client_sqlite::AccountUuid;
use zcash_client_sqlite::{WalletDb, util::SystemClock};
use zcash_protocol::{PoolType, ShieldedPool};
use zcash_voting::{VotingError, WalletDbOpener};

use crate::spend_authority::SharedAuthority;

/// Checks application authority before every stage, including stages of cached pipelines.
#[derive(Clone, Debug)]
pub(super) struct AuthorizedVotingWalletOpener {
    opener: SdkWalletDbOpener,
    account: AccountUuid,
    authority: SharedAuthority,
    revision: u64,
}

impl AuthorizedVotingWalletOpener {
    pub(super) fn new(
        opener: SdkWalletDbOpener,
        account: AccountUuid,
        authority: SharedAuthority,
    ) -> Result<Self, VotingError> {
        let revision = authority.read().unwrap_or_else(|e| e.into_inner()).0;
        let opener = Self {
            opener,
            account,
            authority,
            revision,
        };
        opener.require_authority()?;
        Ok(opener)
    }

    pub(super) fn require_authority(&self) -> Result<(), VotingError> {
        let state = self.authority.read().unwrap_or_else(|e| e.into_inner());
        if state.0 != self.revision {
            return Err(storage(
                "Spend authority changed; reopen the voting session",
            ));
        }
        if !state
            .1
            .authorizes_account_pool(&self.account, PoolType::Shielded(ShieldedPool::Ironwood))
        {
            return Err(storage("Ironwood signing authority is required for voting"));
        }
        Ok(())
    }
}

impl WalletDbOpener for AuthorizedVotingWalletOpener {
    type Conn = rusqlite::Connection;
    type Params = crate::NetworkParams;
    type Clock = SystemClock;
    type Rng = crate::SystemRng;

    fn open_for_read(
        &self,
    ) -> Result<WalletDb<Self::Conn, Self::Params, Self::Clock, Self::Rng>, VotingError> {
        self.require_authority()?;
        self.opener.open_for_read()
    }
}

/// Opens the host wallet database for the voting crate's pipeline stages.
///
/// Read-only by convention rather than by open flag: the crate only reads through the
/// handle, and a read-only connection cannot create the shared-memory index a WAL
/// database needs when no other connection already holds one open.
#[derive(Clone, Debug)]
pub(super) struct SdkWalletDbOpener {
    path: String,
    network_id: u32,
}

impl SdkWalletDbOpener {
    /// An opener for the wallet database at `path` on the SDK network `network_id`.
    ///
    /// Neither is resolved here: the path is checked and the network id parsed on every
    /// [`WalletDbOpener::open_for_read`], so an opener outlives any single handle and
    /// picks up a custom network registered after it was built.
    pub(super) fn new(path: impl Into<String>, network_id: u32) -> Self {
        Self {
            path: path.into(),
            network_id,
        }
    }
}

impl WalletDbOpener for SdkWalletDbOpener {
    type Conn = rusqlite::Connection;
    type Params = crate::NetworkParams;
    type Clock = SystemClock;
    // `WalletDbOpener` is zcash_voting's trait: it names the RNG type here and its
    // `open_for_read` takes none, so this is one place the system RNG is not passed in.
    type Rng = crate::SystemRng;

    fn open_for_read(
        &self,
    ) -> Result<WalletDb<Self::Conn, Self::Params, Self::Clock, Self::Rng>, VotingError> {
        // Load-bearing, not a nicety: SQLite creates the file it is asked to open, so a
        // wrong or not-yet-initialized path would otherwise yield an empty database and
        // fail much later as a missing table.
        if !std::path::Path::new(&self.path).exists() {
            return Err(storage(format!(
                "wallet database not found at {}",
                self.path
            )));
        }

        let network = crate::parse_network(self.network_id).map_err(|e| storage(e.to_string()))?;

        // Mirror `crate::wallet_db` (open + busy_timeout + array vtab + wrap) rather than
        // calling `WalletDb::for_path`, which would leave the connection with SQLite's
        // instant-`SQLITE_BUSY` default. `WalletDb::from_connection` requires the array
        // module to have been loaded on the connection it is given.
        //
        // The wait is the host's own `WALLET_DB_BUSY_TIMEOUT`, not a shorter one of this
        // module's: a pipeline stage reads this file while sync may be writing to it, so it
        // has to tolerate exactly the contention every other wallet handle tolerates. A
        // voting read that gave up sooner would fail a stage on a lock the host itself waits
        // out.
        let conn = rusqlite::Connection::open(&self.path).map_err(|e| {
            storage(format!(
                "failed to open wallet database at {}: {e}",
                self.path
            ))
        })?;
        conn.busy_timeout(crate::WALLET_DB_BUSY_TIMEOUT)
            .map_err(|e| storage(format!("failed to set wallet database busy_timeout: {e}")))?;
        rusqlite::vtab::array::load_module(&conn)
            .map_err(|e| storage(format!("failed to load wallet database array module: {e}")))?;

        Ok(
            WalletDb::from_connection(conn, network, SystemClock, crate::system_rng())
                .with_anchor_retention_interval(crate::anchor_retention_interval(network)),
        )
    }
}

/// Every way this module can fail is a storage failure as far as the crate is concerned.
fn storage(message: impl Into<String>) -> VotingError {
    VotingError::Storage {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::{BTreeSet, HashMap},
        sync::{Arc, RwLock},
    };
    use zcash_client_backend::data_api::spend_authority::{AccountSpendAuthority, SpendAuthority};
    use zcash_protocol::consensus::{NetworkType, Parameters};

    fn declared_authority(account: AccountUuid, pool: ShieldedPool) -> SharedAuthority {
        Arc::new(RwLock::new((
            0,
            SpendAuthority::new(HashMap::from([(
                account,
                AccountSpendAuthority::for_pools(BTreeSet::from([PoolType::Shielded(pool)])),
            )])),
        )))
    }

    #[test]
    fn voting_requires_declared_ironwood_for_the_exact_account() {
        let account = AccountUuid::from_uuid(uuid::Uuid::from_bytes([3; 16]));
        let opener = SdkWalletDbOpener::new("unused-wallet.db", crate::NETWORK_ID_TESTNET);
        let empty = Arc::new(RwLock::new((0, SpendAuthority::none())));
        assert!(AuthorizedVotingWalletOpener::new(opener.clone(), account, empty).is_err());
        let orchard = declared_authority(account, ShieldedPool::Orchard);
        assert!(AuthorizedVotingWalletOpener::new(opener.clone(), account, orchard).is_err());
        let other_account = AccountUuid::from_uuid(uuid::Uuid::from_bytes([4; 16]));
        let other = declared_authority(other_account, ShieldedPool::Ironwood);
        assert!(AuthorizedVotingWalletOpener::new(opener, account, other).is_err());
    }

    #[test]
    fn external_signing_declaration_needs_no_secret_and_revocation_invalidates_cached_opener() {
        let account = AccountUuid::from_uuid(uuid::Uuid::from_bytes([5; 16]));
        let authority = declared_authority(account, ShieldedPool::Ironwood);
        let opener = AuthorizedVotingWalletOpener::new(
            SdkWalletDbOpener::new("unused-wallet.db", crate::NETWORK_ID_TESTNET),
            account,
            Arc::clone(&authority),
        )
        .unwrap();
        assert!(opener.require_authority().is_ok());
        {
            let mut state = authority.write().unwrap();
            state.0 += 1;
            state.1 = SpendAuthority::none();
        }
        assert!(opener.require_authority().is_err());
        let err = match opener.open_for_read() {
            Ok(_) => panic!("Revoked authority must fail before opening the wallet"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("Spend authority changed"));
    }

    #[test]
    fn opens_initialized_wallet_database() {
        let (_dir, path) = crate::voting::test_support::temp_wallet_db(crate::NETWORK_ID_TESTNET);
        let opener = SdkWalletDbOpener::new(&path, crate::NETWORK_ID_TESTNET);
        let db = opener.open_for_read().expect("open");
        assert_eq!(db.params().network_type(), NetworkType::Test);
    }

    #[test]
    fn missing_path_is_a_typed_error() {
        let opener =
            SdkWalletDbOpener::new("/nonexistent/dir/wallet.db", crate::NETWORK_ID_TESTNET);
        // `WalletDb` is not `Debug`, so the success arm cannot go through `unwrap_err`.
        let err = match opener.open_for_read() {
            Ok(_) => panic!("a missing wallet database must not open"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), zcash_voting::VotingErrorKind::Storage);
        assert!(err.to_string().contains("/nonexistent/dir/wallet.db"));
    }
}
