use super::*;
use prost::Message;
use secrecy::ExposeSecret;
use zcash_client_backend::{
    data_api::{
        Account as _, MaxSpendMode as WalletMaxSpendMode,
        testing::{AddressType, TestBuilder, TestState},
        wallet::ConfirmationsPolicy as WalletConfirmationsPolicy,
    },
    proto::proposal::Proposal as ProposalProto,
};
use zcash_client_sqlite::testing::{
    BlockCache,
    db::{TestDb, TestDbFactory},
};
use zcash_keys::{address::Address, keys::Era};
use zcash_primitives::block::BlockHash;
use zcash_protocol::{ShieldedPool, local_consensus::LocalNetwork, value::Zatoshis};

use crate::{
    send_max::{SendMaxRequest, propose},
    size_bound::TransactionSizeBound,
    spend_authority::FfiAccountSpendAuthority,
};

type TestWallet = TestState<BlockCache, TestDb, LocalNetwork>;

fn funded_mixed_wallet() -> TestWallet {
    let mut st = TestBuilder::new()
        .with_data_store_factory(TestDbFactory::file_backed())
        .with_block_cache(BlockCache::new())
        .with_account_from_sapling_activation(BlockHash([0; 32]))
        .build();
    let usk = st.test_account().unwrap().usk();
    let sapling = usk.sapling().unwrap().to_diversifiable_full_viewing_key();
    let orchard = orchard::keys::FullViewingKey::from(usk.orchard().unwrap());
    let (first, _, _) = st.generate_next_block(
        &sapling,
        AddressType::DefaultExternal,
        Zatoshis::const_from_u64(70_000),
    );
    st.generate_next_block(
        &orchard,
        AddressType::DefaultExternal,
        Zatoshis::const_from_u64(100_000),
    );
    for _ in 0..10 {
        st.generate_empty_block();
    }
    let tip = st.latest_cached_block().unwrap().height();
    st.scan_cached_blocks(
        first,
        usize::try_from(u32::from(tip) - u32::from(first) + 1).unwrap(),
    );
    st
}

fn register_fixture_network() {
    assert!(crate::zcashlc_set_custom_network(
        crate::NETWORK_ID_REGTEST,
        1,
        100_000,
        100_000,
        100_000,
        100_000,
        100_000,
        -1,
        -1,
        -1,
        -1,
        -1,
    ));
}

fn orchard_authority(st: &TestWallet) -> FfiAccountSpendAuthority {
    FfiAccountSpendAuthority {
        account_uuid: *st.test_account().unwrap().id().expose_uuid().as_bytes(),
        transparent: false,
        sapling: false,
        orchard: true,
        ironwood: false,
    }
}

#[test]
fn funded_mixed_pool_summary_roundtrips_ffi_and_revocation_without_secrets() {
    let _network = crate::lock_custom_network();
    register_fixture_network();
    let st = funded_mixed_wallet();
    let path = st.wallet().conn().path().unwrap().as_bytes();
    let grant = orchard_authority(&st);
    for (entries, orchard_spendable, orchard_watch_only) in [
        (std::slice::from_ref(&grant), 100_000, 0),
        (&[][..], 0, 100_000),
        (std::slice::from_ref(&grant), 100_000, 0),
    ] {
        let summary = unsafe {
            crate::zcashlc_get_wallet_summary(
                path.as_ptr(),
                path.len(),
                crate::NETWORK_ID_REGTEST,
                ConfirmationsPolicy::default(),
                entries.as_ptr(),
                entries.len(),
            )
        };
        assert!(!summary.is_null());
        let summary_ref = unsafe { &*summary };
        assert_eq!(summary_ref.account_balances_len, 1);
        let balance = unsafe { &*summary_ref.account_balances };
        assert_eq!(balance.account_uuid, grant.account_uuid);
        assert_eq!(balance.orchard_balance.spendable_value, orchard_spendable);
        assert_eq!(balance.orchard_balance.watch_only_value, orchard_watch_only);
        assert_eq!(balance.sapling_balance.spendable_value, 0);
        assert_eq!(balance.sapling_balance.watch_only_value, 70_000);
        assert_eq!(
            balance.orchard_balance.spendable_value
                + balance.orchard_balance.watch_only_value
                + balance.sapling_balance.watch_only_value,
            170_000
        );
        unsafe { zcashlc_free_wallet_summary(summary) };
    }
}

#[test]
fn saved_proposal_creation_is_sdk_gated_for_usk_and_secret_free_pczt() {
    let _network = crate::lock_custom_network();
    register_fixture_network();
    let mut st = funded_mixed_wallet();
    let grant = orchard_authority(&st);
    let initial = FfiAccountSpendAuthority {
        sapling: true,
        ..orchard_authority(&st)
    };
    let authority = unsafe { crate::spend_authority::from_ffi(&initial, 1) }.unwrap();
    let network = *st.network();
    let account = st.test_account().unwrap().id();
    // The transparent payment is output-only and must not require transparent signing authority.
    let recipient = Address::Transparent(transparent::address::TransparentAddress::PublicKeyHash(
        [7; 20],
    ))
    .to_zcash_address(&network);
    let proposal = propose(
        st.wallet_mut(),
        &network,
        account,
        SendMaxRequest {
            pools: &[ShieldedPool::Orchard],
            mode: WalletMaxSpendMode::MaxSpendable,
            recipient,
            memo: None,
            confirmations_policy: WalletConfirmationsPolicy::default(),
            size_bound: TransactionSizeBound::CONSENSUS,
        },
        "saved_proposal_authority_test",
        &authority,
    )
    .unwrap();
    let proposal = ProposalProto::from_standard_proposal(&proposal).encode_to_vec();
    let path = st.wallet().conn().path().unwrap().as_bytes();
    let usk = st.test_account().unwrap().usk().to_bytes(Era::Orchard);
    let usk = usk.expose_secret();
    let account_bytes = account.expose_uuid().into_bytes();
    // Removing an unrelated pool or changing another account leaves the saved proposal usable.
    let unrelated = FfiAccountSpendAuthority {
        account_uuid: [9; 16],
        transparent: true,
        sapling: true,
        orchard: false,
        ironwood: true,
    };
    let unrelated_changes = [grant, unrelated];
    let revoked_input = [FfiAccountSpendAuthority {
        orchard: false,
        sapling: true,
        ..orchard_authority(&st)
    }];
    for (entries, allowed) in [(&revoked_input[..], false), (&unrelated_changes[..], true)] {
        let pczt = unsafe {
            crate::zcashlc_create_pczt_from_proposal(
                path.as_ptr(),
                path.len(),
                crate::NETWORK_ID_REGTEST,
                proposal.as_ptr(),
                proposal.len(),
                account_bytes.as_ptr(),
                FfiTransactionSizeBound::CONSENSUS,
                entries.as_ptr(),
                entries.len(),
            )
        };
        assert_eq!(
            !pczt.is_null(),
            allowed,
            "unsigned PCZT follows current SDK input authority"
        );
        unsafe { zcashlc_free_boxed_slice(pczt) };
        let txids = unsafe {
            crate::zcashlc_create_proposed_transactions(
                path.as_ptr(),
                path.len(),
                proposal.as_ptr(),
                proposal.len(),
                usk.as_ptr(),
                usk.len(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                crate::NETWORK_ID_REGTEST,
                0,
                FfiTransactionSizeBound::CONSENSUS,
                entries.as_ptr(),
                entries.len(),
            )
        };
        assert_eq!(
            !txids.is_null(),
            allowed,
            "an explicit USK does not bypass SDK input authority"
        );
        unsafe { zcashlc_free_txids(txids) };
    }
}
