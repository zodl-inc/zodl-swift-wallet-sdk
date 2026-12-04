//! Decodes application-declared signing capability without receiving spending keys.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, RwLock};

use anyhow::{anyhow, ensure};
use zcash_client_backend::data_api::spend_authority::{AccountSpendAuthority, SpendAuthority};
use zcash_client_sqlite::AccountUuid;
use zcash_protocol::{PoolType, ShieldedPool};

/// One account's derived-pool signing capabilities. No standalone key or script is authorized.
///
/// An authority array passed to the FFI must contain the stated number of initialized, aligned
/// entries in one readable allocation, immutable for the call. Null is valid only for zero entries.
#[repr(C)]
pub struct FfiAccountSpendAuthority {
    pub(crate) account_uuid: [u8; 16],
    pub(crate) transparent: bool,
    pub(crate) sapling: bool,
    pub(crate) orchard: bool,
    pub(crate) ironwood: bool,
}

/// A live application authority shared with voting, Ledger signing, and summary caches.
pub struct SpendAuthorityHandle {
    state: SharedAuthority,
}

pub(crate) type SharedAuthority = Arc<RwLock<(u64, SpendAuthority<AccountUuid>)>>;

/// Creates an empty authority. Free with [`zcashlc_spend_authority_free`].
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_spend_authority_new() -> *mut SpendAuthorityHandle {
    Box::into_raw(Box::new(SpendAuthorityHandle {
        state: Arc::new(RwLock::new((0, SpendAuthority::none()))),
    }))
}

/// Atomically replaces the authority and invalidates live signing sessions and summary caches.
///
/// # Safety
///
/// `handle` must be live and non-null. The entry array follows [`from_ffi`]'s contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_spend_authority_update(
    handle: *const SpendAuthorityHandle,
    entries: *const FfiAccountSpendAuthority,
    len: usize,
) -> bool {
    let result = ffi_helpers::panic::catch_panic(|| {
        let handle =
            unsafe { handle.as_ref() }.ok_or_else(|| anyhow!("Authority handle is null"))?;
        let authority = unsafe { from_ffi(entries, len)? };
        let mut state = handle.state.write().unwrap_or_else(|e| e.into_inner());
        state.0 = state
            .0
            .checked_add(1)
            .ok_or_else(|| anyhow!("Authority revision overflow"))?;
        state.1 = authority;
        Ok(true)
    });
    crate::unwrap_exc_or(result, false)
}

/// Releases the caller's authority handle; sessions retain their own shared reference.
///
/// # Safety
///
/// `handle` must be null or returned by [`zcashlc_spend_authority_new`] and not previously freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_spend_authority_free(handle: *mut SpendAuthorityHandle) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

/// Borrows the current shared authority from a live host handle.
///
/// # Safety
///
/// `handle` must be live and non-null for the duration of this call.
pub(crate) unsafe fn shared(
    handle: *const SpendAuthorityHandle,
) -> anyhow::Result<SharedAuthority> {
    unsafe { handle.as_ref() }
        .map(|handle| Arc::clone(&handle.state))
        .ok_or_else(|| anyhow!("Authority handle is null"))
}

/// Enforces the SDK's current declaration for a proposal's account and actual input pools.
///
/// This is additional SDK policy; librustzcash's creation APIs do not require the declaration.
pub(crate) fn require_proposal<FeeRule, NoteRef, Db>(
    proposal: &zcash_client_backend::proposal::Proposal<FeeRule, NoteRef>,
    account: AccountUuid,
    authority: &SpendAuthority<AccountUuid>,
    db: &Db,
) -> anyhow::Result<()>
where
    Db: zcash_client_backend::data_api::WalletRead<AccountId = AccountUuid>,
    Db::Error: std::fmt::Display,
{
    for pool in [
        PoolType::Transparent,
        PoolType::Shielded(ShieldedPool::Sapling),
        PoolType::Shielded(ShieldedPool::Orchard),
        PoolType::Shielded(ShieldedPool::Ironwood),
    ] {
        ensure!(
            !proposal.steps().iter().any(|step| step.input_in_pool(pool))
                || authority.authorizes_account_pool(&account, pool),
            "The proposal requires signing authority not declared by the application"
        );
    }
    for step in proposal.steps() {
        for input in step.transparent_inputs() {
            let metadata = db
                .get_transparent_address_metadata(account, input.recipient_address())
                .map_err(|e| anyhow!("Could not read transparent input metadata: {e}"))?;
            ensure!(
                metadata.is_some_and(|m| matches!(
                    m.source(),
                    zcash_client_backend::wallet::TransparentAddressSource::Derived { .. }
                )),
                "Standalone transparent inputs are not authorized by derived-pool authority"
            );
        }
    }
    Ok(())
}

/// Requires the declared ability to sign Orchard notes before migration work begins.
///
/// # Safety
///
/// The entry array follows [`from_ffi`]'s contract; `account` must be readable for 16 bytes.
pub(crate) unsafe fn require_orchard(
    entries: *const FfiAccountSpendAuthority,
    len: usize,
    account: *const u8,
) -> anyhow::Result<()> {
    let authority = unsafe { from_ffi(entries, len)? };
    let account = crate::account_uuid_from_bytes(account)?;
    ensure!(
        authority.authorizes_account_pool(&account, PoolType::Shielded(ShieldedPool::Orchard)),
        "Orchard signing authority is required for migration"
    );
    Ok(())
}

/// Decodes one immutable authority snapshot; missing accounts have no authority.
///
/// # Safety
///
/// If `len` is nonzero, `ptr` must point to `len` initialized, aligned elements in one allocation
/// and remain readable and immutable for the call. A null pointer is permitted only for an empty
/// snapshot.
pub(crate) unsafe fn from_ffi(
    ptr: *const FfiAccountSpendAuthority,
    len: usize,
) -> anyhow::Result<SpendAuthority<AccountUuid>> {
    ensure!(
        len <= isize::MAX as usize / std::mem::size_of::<FfiAccountSpendAuthority>(),
        "Spend authority is too large"
    );
    let entries = if len == 0 {
        &[]
    } else {
        ensure!(!ptr.is_null(), "Spend authority pointer is null");
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    let mut accounts = HashMap::new();
    for entry in entries {
        let account = AccountUuid::from_uuid(uuid::Uuid::from_bytes(entry.account_uuid));
        let pools = [
            (entry.transparent, PoolType::Transparent),
            (entry.sapling, PoolType::Shielded(ShieldedPool::Sapling)),
            (entry.orchard, PoolType::Shielded(ShieldedPool::Orchard)),
            (entry.ironwood, PoolType::Shielded(ShieldedPool::Ironwood)),
        ]
        .into_iter()
        .filter_map(|(held, pool)| held.then_some(pool))
        .collect::<BTreeSet<_>>();
        if accounts
            .insert(account, AccountSpendAuthority::for_pools(pools))
            .is_some()
        {
            return Err(anyhow!("Duplicate account in spend authority"));
        }
    }
    Ok(SpendAuthority::new(accounts))
}

#[cfg(test)]
pub(crate) fn fixture_handle(state: SharedAuthority) -> SpendAuthorityHandle {
    SpendAuthorityHandle { state }
}

#[cfg(test)]
pub(crate) unsafe fn fixture_authority(account: *const u8) -> [FfiAccountSpendAuthority; 1] {
    // Wallet fixtures own the software seed for the account they explicitly name.
    let account = crate::account_uuid_from_bytes(account).expect("fixture account UUID");
    [FfiAccountSpendAuthority {
        account_uuid: *account.expose_uuid().as_bytes(),
        transparent: true,
        sapling: true,
        orchard: true,
        ironwood: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_snapshot_authorizes_nothing() {
        let authority = unsafe { from_ffi(std::ptr::null(), 0) }.unwrap();
        assert!(authority.accounts().is_empty());
        assert!(unsafe { from_ffi(std::ptr::null(), 1) }.is_err());
    }

    #[test]
    fn authority_is_per_account_and_pool_and_rejects_duplicates() {
        let entry = FfiAccountSpendAuthority {
            account_uuid: [1; 16],
            transparent: false,
            sapling: false,
            orchard: true,
            ironwood: false,
        };
        let authority = unsafe { from_ffi(&entry, 1) }.unwrap();
        let account = AccountUuid::from_uuid(uuid::Uuid::from_bytes(entry.account_uuid));
        assert!(
            authority.authorizes_account_pool(&account, PoolType::Shielded(ShieldedPool::Orchard))
        );
        assert!(!authority.authorizes_account_pool(&account, PoolType::Transparent));
        assert!(
            !authority
                .authorizes_account_pool(&account, PoolType::Shielded(ShieldedPool::Ironwood))
        );
        let duplicate = FfiAccountSpendAuthority { ..entry };
        let entries = [entry, duplicate];
        assert!(unsafe { from_ffi(entries.as_ptr(), entries.len()) }.is_err());
    }

    #[test]
    fn live_updates_replace_authority_and_survive_the_host_handle() {
        let handle = zcashlc_spend_authority_new();
        let shared = unsafe { shared(handle) }.unwrap();
        let entry = FfiAccountSpendAuthority {
            account_uuid: [7; 16],
            transparent: false,
            sapling: false,
            orchard: false,
            ironwood: true,
        };
        let account = AccountUuid::from_uuid(uuid::Uuid::from_bytes(entry.account_uuid));
        assert!(unsafe { zcashlc_spend_authority_update(handle, &entry, 1) });
        let captured = shared.read().unwrap().clone();
        assert!(
            captured
                .1
                .authorizes_account_pool(&account, PoolType::Shielded(ShieldedPool::Ironwood),)
        );
        assert!(!unsafe { zcashlc_spend_authority_update(handle, std::ptr::null(), 1) });
        assert_eq!(shared.read().unwrap().0, captured.0);
        assert!(unsafe { zcashlc_spend_authority_update(handle, std::ptr::null(), 0) });
        unsafe { zcashlc_spend_authority_free(handle) };
        let current = shared.read().unwrap();
        assert_eq!(current.0, captured.0 + 1);
        assert!(current.1.accounts().is_empty());
        assert!(!captured.1.accounts().is_empty());
    }
}
