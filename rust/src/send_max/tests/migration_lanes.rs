//! Characterization tests for the two migration lanes that share upstream's send-max with the
//! user's Send Max, pinning that neither picked up Send Max's size bound, and that only the
//! immediate lane's refusal of a sweep over the relay limit is classified as Send Max's is.
//!
//! - The immediate migration lane, [`crate::propose_migration_sweep`], is what
//!   `zcashlc_propose_send_max_transfer` runs with `SendMaxLane::OrchardMigrationSweep` or
//!   `SendMaxLane::SaplingMigrationSweep`. The Swift SDK calls it with `MaxSpendable` only.
//! - The turnstile, [`crate::migration_turnstile::propose_orchard_to_ironwood`], runs with
//!   `Everything` behind its NU6.3 gate.
//!
//! Upstream holds every send-max, a lane's included, to the relay limit of ZIP 273, so neither
//! lane proposes a sweep of more notes than one transaction can relay. The immediate lane reports
//! that refusal as too large, as the user's Send Max over the same wallet is refused; the
//! turnstile reports it as it reports its other failures. Within the relay limit, each lane
//! proposes a sweep that a size bound would refuse.

use zcash_protocol::consensus::NetworkUpgrade;

use super::*;
use crate::migration_turnstile::propose_orchard_to_ironwood;

/// The height NU6.3 activates at on [`ironwood_network`], after every note the fixtures here
/// receive, so the notes are ordinary pre-NU6.3 Orchard notes and the chain tip is past it.
const NU6_3_HEIGHT: u32 = 100_030;

/// The test harness's default network, with NU6 through NU6.2 active from NU5 and NU6.3 from
/// [`NU6_3_HEIGHT`].
fn ironwood_network() -> LocalNetwork {
    let base = TestBuilder::<(), ()>::DEFAULT_NETWORK;
    let activation = |upgrade| {
        base.activation_height(upgrade)
            .expect("the test harness's default network activates every upgrade through NU5")
    };
    LocalNetwork::new(&[
        (
            NetworkUpgrade::Overwinter,
            activation(NetworkUpgrade::Overwinter),
        ),
        (NetworkUpgrade::Nu6_2, activation(NetworkUpgrade::Nu5)),
        (NetworkUpgrade::Nu6_3, BlockHeight::from_u32(NU6_3_HEIGHT)),
    ])
    .expect("the heights do not go backwards")
}

/// An unscanned wallet on [`ironwood_network`].
fn unscanned_ironwood_wallet() -> TestWallet {
    TestBuilder::new()
        .with_network(ironwood_network())
        .with_data_store_factory(TestDbFactory::default())
        .with_block_cache(BlockCache::new())
        .with_account_from_sapling_activation(BlockHash([0; 32]))
        .build()
}

/// Mines empty blocks until the chain tip is past NU6.3's activation, then scans from `first`.
fn scan_past_nu6_3(st: &mut TestWallet, first: BlockHeight) {
    while u32::from(st.latest_cached_block().unwrap().height()) < NU6_3_HEIGHT {
        st.generate_empty_block();
    }
    scan_from(st, first);
}

/// An Ironwood-era wallet holding one spendable Orchard note of each value in `values`.
fn ironwood_wallet_with_orchard_notes(values: &[u64]) -> TestWallet {
    let mut st = unscanned_ironwood_wallet();
    let fvk = orchard_fvk(&st);
    let heights: Vec<BlockHeight> = values
        .iter()
        .map(|value| {
            st.generate_next_block(
                &fvk,
                AddressType::DefaultExternal,
                Zatoshis::const_from_u64(*value),
            )
            .0
        })
        .collect();
    let first = match heights.first() {
        Some(height) => *height,
        None => st.generate_empty_block().0,
    };
    scan_past_nu6_3(&mut st, first);
    st
}

/// An Ironwood-era wallet holding `count` spendable Orchard notes, as
/// [`wallet_with_note_count`] builds them.
fn ironwood_wallet_with_note_count(count: usize) -> TestWallet {
    let mut st = unscanned_ironwood_wallet();
    let first = receive_many_orchard_notes(&mut st, count);
    scan_past_nu6_3(&mut st, first);
    st
}

/// An Ironwood-era wallet holding one spendable note of each value in `sapling` in the Sapling
/// pool and of each value in `orchard` in the Orchard pool.
fn ironwood_wallet_with_sapling_and_orchard_notes(sapling: &[u64], orchard: &[u64]) -> TestWallet {
    let mut st = unscanned_ironwood_wallet();
    let sapling_key = st.test_account_sapling().unwrap().clone();
    let fvk = orchard_fvk(&st);
    let mut heights: Vec<BlockHeight> = Vec::new();
    for value in sapling {
        let output = FakeCompactOutput::new(
            sapling_key.clone(),
            AddressType::DefaultExternal,
            Zatoshis::const_from_u64(*value),
        );
        heights.push(st.generate_next_block_multi(&[output]).0);
    }
    for value in orchard {
        heights.push(
            st.generate_next_block(
                &fvk,
                AddressType::DefaultExternal,
                Zatoshis::const_from_u64(*value),
            )
            .0,
        );
    }
    let first = match heights.first() {
        Some(height) => *height,
        None => st.generate_empty_block().0,
    };
    scan_past_nu6_3(&mut st, first);
    st
}

/// Receives one more Orchard note of [`NOTE_VALUE`] in a new block and scans it, so the wallet
/// holds a note that is not yet spendable under the default confirmations policy.
fn receive_unconfirmed_note(st: &mut TestWallet) {
    let fvk = orchard_fvk(st);
    let (height, _, _) = st.generate_next_block(
        &fvk,
        AddressType::DefaultExternal,
        Zatoshis::const_from_u64(NOTE_VALUE),
    );
    scan_from(st, height);
}

/// The immediate migration lane's Orchard sweep against the test wallet's account.
fn propose_immediate(st: &mut TestWallet) -> Result<TestProposal, ClassifiedError> {
    propose_sweep(st, ShieldedPool::Orchard)
}

/// The immediate migration lane against the test wallet's account, as the Swift SDK calls it:
/// to the account's own address, no memo, `MaxSpendable`, the default confirmations policy,
/// spending from `source`.
fn propose_sweep(
    st: &mut TestWallet,
    source: ShieldedPool,
) -> Result<TestProposal, ClassifiedError> {
    let account = st.test_account().unwrap().id();
    let network = *st.network();
    let own = Address::from(
        st.test_account()
            .unwrap()
            .usk()
            .to_unified_full_viewing_key()
            .default_address(zcash_keys::keys::UnifiedAddressRequest::AllAvailableKeys)
            .unwrap()
            .0,
    )
    .to_zcash_address(st.network());
    crate::propose_migration_sweep(
        st.wallet_mut(),
        &network,
        account,
        source,
        own,
        None,
        MaxSpendMode::MaxSpendable,
        ConfirmationsPolicy::default(),
        CONTEXT,
    )
}

/// The turnstile against the test wallet's account.
fn propose_turnstile(st: &mut TestWallet) -> anyhow::Result<TestProposal> {
    let account = st.test_account().unwrap().id();
    let network = *st.network();
    propose_orchard_to_ironwood(st.wallet_mut(), &network, account)
}

/// A lane's error is plain `anyhow` text, as on main: no [`ClassifiedError`] reaches the report.
fn assert_unclassified(e: &anyhow::Error) {
    assert!(e.downcast_ref::<ClassifiedError>().is_none(), "{e}");
}

// The relay limit

/// More Orchard notes than one transaction can spend within the relay limit of ZIP 273 (an
/// Orchard action with its signature and its share of the proof is a little over 3 kB, so the
/// limit of 320,000 bytes holds about 100 of them), though few enough to fit a block.
const OVER_RELAY_LIMIT: usize = 150;

/// The immediate lane refuses a sweep over the relay limit when it is proposed, as
/// [`ErrorKind::TransactionTooLarge`] with the same message as the user's Send Max over the same
/// wallet, so the wallet can tell the user why the sweep cannot go in one transaction.
#[test]
fn the_immediate_lane_refuses_a_sweep_over_the_relay_limit() {
    let mut st = wallet_with_note_count(OVER_RELAY_LIMIT);

    let lane = propose_immediate(&mut st).expect_err("the sweep is too large to relay");
    assert_eq!(lane.kind(), ErrorKind::TransactionTooLarge);
    assert_eq!(lane.amounts(), None);

    let recipient = external_recipient(&st);
    let user = refusal(&mut st, user_send_max(recipient, None));
    assert_eq!(user.kind(), ErrorKind::TransactionTooLarge);
    assert_eq!(lane.message(), user.message());
}

/// The turnstile refuses a sweep over the relay limit when it is proposed, with upstream's text
/// behind its original prefix, unclassified.
#[test]
fn the_turnstile_refuses_a_sweep_over_the_relay_limit() {
    let mut st = ironwood_wallet_with_note_count(OVER_RELAY_LIMIT);

    let e = propose_turnstile(&mut st).expect_err("the sweep is too large to relay");

    assert!(
        e.to_string()
            .starts_with("Error creating the migration proposal: "),
        "{e}"
    );
    assert_unclassified(&e);
}

// No size bound

/// More notes than the phone bound of 75 shielded actions admits, but few enough for the relay
/// limit: the case a size bound changes for the user's Send Max and must not change for a
/// migration.
const OVER_PHONE_BOUND: usize = 80;

/// A bound of the kind a phone holds its own sends to.
fn phone_bound() -> TransactionSizeBound {
    TransactionSizeBound::CONSENSUS
        .with_max_bytes(250_000)
        .with_max_shielded_actions(75)
}

/// The migration lanes take no size bound: a sweep of more notes than a phone bound admits, within
/// the relay limit, proposes exactly as before, though the same bound refuses the user's Send Max
/// over the same wallet.
#[test]
fn neither_lane_is_size_bounded_but_send_max_is() {
    let mut st = wallet_with_note_count(OVER_PHONE_BOUND);

    let sweep = propose_immediate(&mut st).expect("the immediate lane proposes the sweep");
    assert_eq!(spent_note_count(&sweep), OVER_PHONE_BOUND);
    assert!(
        sweep
            .check_transaction_size(st.network(), MaxTransactionSize::ZIP_273_DEFAULT)
            .is_ok(),
        "the sweep is within the relay limit"
    );
    assert!(
        phone_bound().check(&sweep, st.network()).is_err(),
        "a bounded sweep of the same notes would be refused"
    );

    let recipient = external_recipient(&st);
    let unbounded = propose_max(&mut st, user_send_max(recipient.clone(), None))
        .expect("an unbounded Send Max of the same notes proposes");
    assert_eq!(spent_note_count(&unbounded), OVER_PHONE_BOUND);
    let e = refusal(
        &mut st,
        SendMaxRequest {
            size_bound: phone_bound(),
            ..user_send_max(recipient, None)
        },
    );
    assert_eq!(e.kind(), ErrorKind::TransactionTooLarge);

    let mut ironwood = ironwood_wallet_with_note_count(OVER_PHONE_BOUND);
    let migration = propose_turnstile(&mut ironwood).expect("the turnstile proposes the sweep");
    assert_eq!(spent_note_count(&migration), OVER_PHONE_BOUND);
    assert!(phone_bound().check(&migration, ironwood.network()).is_err());
}

// Modes and gates

/// `MaxSpendable` leaves a note that is not yet spendable behind; `Everything` refuses.
#[test]
fn the_immediate_lane_sweeps_what_is_spendable_and_the_turnstile_everything() {
    let mut st = ironwood_wallet_with_orchard_notes(&[NOTE_VALUE]);
    receive_unconfirmed_note(&mut st);

    let sweep = propose_immediate(&mut st).expect("the immediate lane proposes the sweep");
    assert_eq!(spent_note_count(&sweep), 1);
    // Only the spendable note is swept, and all of it: the sweep pays its value less the fee.
    assert_eq!(
        u64::from(payment_total(&sweep)) + u64::from(total_fee(&sweep)),
        NOTE_VALUE
    );

    let e = propose_turnstile(&mut st).expect_err("the turnstile refuses unspendable funds");
    assert!(
        e.to_string()
            .starts_with("Error creating the migration proposal: "),
        "{e}"
    );
    assert_unclassified(&e);
}

/// The turnstile refuses before NU6.3 with its original message; the immediate lane has no
/// such gate.
#[test]
fn only_the_turnstile_is_gated_on_nu6_3() {
    let mut st = funded_wallet();
    assert_eq!(st.network().activation_height(NetworkUpgrade::Nu6_3), None);

    let e = propose_turnstile(&mut st).expect_err("NU6.3 is not active");
    assert_eq!(
        e.to_string(),
        "Ironwood (NU6.3) is not active yet; there is nothing to migrate to."
    );
    assert_unclassified(&e);

    propose_immediate(&mut st).expect("the immediate lane has no NU6.3 gate");
}

// Errors

/// The immediate lane reports through the shared classifier, under the FFI's call site.
#[test]
fn the_immediate_lane_reports_errors_as_before() {
    let mut empty = wallet_with_orchard_notes(&[]);
    let e = propose_immediate(&mut empty).expect_err("nothing to sweep");
    assert_eq!(e.kind(), ErrorKind::InsufficientFunds);
    assert_eq!(e.amounts().map(|s| s.available), Some(Zatoshis::ZERO));
    assert_redacted(&e, &[]);

    let mut unscanned = unscanned_wallet();
    let e = propose_immediate(&mut unscanned).expect_err("nothing scanned");
    assert_eq!(e.kind(), ErrorKind::ScanRequired);
}

/// The turnstile reports upstream's own text behind its original prefix, unclassified.
#[test]
fn the_turnstile_reports_errors_as_before() {
    let mut st = ironwood_wallet_with_orchard_notes(&[]);

    let e = propose_turnstile(&mut st).expect_err("nothing to migrate");

    assert!(
        e.to_string()
            .starts_with("Error creating the migration proposal: Insufficient balance"),
        "{e}"
    );
    assert_unclassified(&e);
}

// The source pool

/// The pools of the notes a proposal spends, one per note.
fn spent_note_pools(proposal: &TestProposal) -> Vec<ShieldedPool> {
    proposal
        .steps()
        .iter()
        .filter_map(|step| step.shielded_inputs())
        .flat_map(|inputs| inputs.notes().iter().map(|note| note.note().pool()))
        .collect()
}

/// The Sapling sweep spends Sapling notes only, and pays into Ironwood.
#[test]
fn the_sapling_sweep_spends_only_sapling_notes_and_pays_into_ironwood() {
    let mut st =
        ironwood_wallet_with_sapling_and_orchard_notes(&[NOTE_VALUE, NOTE_VALUE], &[NOTE_VALUE]);

    let sweep = propose_sweep(&mut st, ShieldedPool::Sapling).expect("the Sapling sweep proposes");

    assert_eq!(spent_note_count(&sweep), 2);
    assert!(
        spent_note_pools(&sweep)
            .iter()
            .all(|pool| *pool == ShieldedPool::Sapling)
    );
    assert_eq!(
        sweep
            .steps()
            .first()
            .payment_pools()
            .values()
            .collect::<Vec<_>>(),
        vec![&PoolType::IRONWOOD]
    );
    assert_eq!(
        payment_total(&sweep) + total_fee(&sweep),
        Some(Zatoshis::const_from_u64(2 * NOTE_VALUE))
    );
}

/// The Orchard sweep leaves the wallet's Sapling notes behind.
#[test]
fn the_orchard_sweep_leaves_sapling_notes_behind() {
    let mut st =
        ironwood_wallet_with_sapling_and_orchard_notes(&[NOTE_VALUE, NOTE_VALUE], &[NOTE_VALUE]);

    let sweep = propose_sweep(&mut st, ShieldedPool::Orchard).expect("the Orchard sweep proposes");

    assert_eq!(spent_note_count(&sweep), 1);
    assert!(
        spent_note_pools(&sweep)
            .iter()
            .all(|pool| *pool == ShieldedPool::Orchard)
    );
    assert_eq!(
        sweep
            .steps()
            .first()
            .payment_pools()
            .values()
            .collect::<Vec<_>>(),
        vec![&PoolType::IRONWOOD]
    );
    assert_eq!(
        payment_total(&sweep) + total_fee(&sweep),
        Some(Zatoshis::const_from_u64(NOTE_VALUE))
    );
}

/// More Sapling notes than one transaction can spend within the relay limit of ZIP 273 (the size
/// estimate counts a Sapling spend in its 384-byte v4 form, so the limit of 320,000 bytes holds
/// about 800 of them), though few enough to fit a block.
const SAPLING_NOTES_OVER_RELAY_LIMIT: usize = 900;

/// Where NU7 is not active, ZIP 218 sets no limit, so a Sapling sweep over the relay limit is
/// refused when it is proposed as [`ErrorKind::TransactionTooLarge`], with the same message as the
/// user's Send Max over the same wallet. Where NU7 is active, ZIP 218's limit refuses the sweep
/// first, at about a third of the relay limit (the next test).
#[test]
fn the_sapling_sweep_over_the_relay_limit_is_refused_as_too_large() {
    let mut st = wallet_with_sapling_notes_on(
        TestBuilder::<(), ()>::DEFAULT_NETWORK,
        SAPLING_NOTES_OVER_RELAY_LIMIT,
    );

    let lane =
        propose_sweep(&mut st, ShieldedPool::Sapling).expect_err("the sweep is too large to relay");
    assert_eq!(lane.kind(), ErrorKind::TransactionTooLarge);
    assert_eq!(lane.amounts(), None);

    let recipient = external_recipient(&st);
    let user = refusal(&mut st, user_send_max(recipient, None));
    assert_eq!(user.kind(), ErrorKind::TransactionTooLarge);
    assert_eq!(lane.message(), user.message());
}

/// A Sapling sweep of more notes than ZIP 218 lets one transaction hold is refused as an action
/// limit, as the user's Send Max over the same wallet is.
#[test]
fn the_sapling_sweep_over_a_zip_218_limit_is_refused_as_an_action_limit() {
    let mut st = wallet_with_sapling_notes_on(nu8_network(), SAPLING_NOTES_OVER_ZIP_218);

    let e = propose_sweep(&mut st, ShieldedPool::Sapling).expect_err("the sweep is over the limit");

    assert_eq!(e.kind(), ErrorKind::ShieldedActionLimitExceeded);
    assert_eq!(e.amounts(), None);
}

/// A wallet with no Sapling notes has nothing for the Sapling sweep to spend.
#[test]
fn the_sapling_sweep_of_a_wallet_without_sapling_notes_is_insufficient_funds() {
    let mut st = ironwood_wallet_with_orchard_notes(&[NOTE_VALUE]);

    let e = propose_sweep(&mut st, ShieldedPool::Sapling).expect_err("nothing to sweep");

    assert_eq!(e.kind(), ErrorKind::InsufficientFunds);
}

// The transaction id a sweep PCZT commits to

/// The SDK keys an immediate sweep's "never rejected" mark on the id its PCZT commits to, read
/// when the PCZT is created. The id is known then, is the same after the PCZT is serialized and
/// parsed again (as an app moving it to a signer and back does), and is the id of the
/// transaction finally extracted from it once proved and signed.
#[test]
fn an_immediate_sweep_pczt_has_a_stable_txid_from_creation() {
    let mut st = ironwood_wallet_with_orchard_notes(&[NOTE_VALUE, NOTE_VALUE]);
    let sweep = propose_immediate(&mut st).expect("the immediate lane proposes the sweep");
    let account = st.test_account().unwrap().id();

    let pczt = st
        .create_pczt_from_proposal::<Infallible, _, Infallible>(
            account,
            zcash_client_backend::wallet::OvkPolicy::Sender,
            &sweep,
            None,
        )
        .expect("the sweep builds a PCZT");
    let bytes = pczt.serialize().expect("the PCZT serializes");

    let txid = crate::pczt_txid::pczt_txid(&bytes).expect("a fresh PCZT has a txid");
    assert_ne!(txid, [0u8; 32]);

    let reparsed = pczt::Pczt::parse(&bytes)
        .expect("the PCZT parses")
        .serialize()
        .expect("the reparsed PCZT serializes");
    assert_eq!(crate::pczt_txid::pczt_txid(&reparsed).unwrap(), txid);
    assert_eq!(
        crate::pczt_txid::pczt_txid(&bytes).unwrap(),
        txid,
        "deterministic"
    );

    // Prove and sign the reparsed PCZT, then extract the transaction.
    let pczt = pczt::Pczt::parse(&reparsed).unwrap();
    let branch_id =
        zcash_protocol::consensus::BranchId::try_from(*pczt.global().consensus_branch_id())
            .unwrap();
    let proving_key = |pool| {
        zcash_primitives::transaction::builder::cached_orchard_proving_key(
            zcash_primitives::transaction::components::orchard::bundle_version_for_branch(
                branch_id, pool,
            )
            .expect("the branch supports the pool")
            .circuit_version(),
        )
    };
    let mut prover = pczt::roles::prover::Prover::new(pczt).expect("the built PCZT is valid");
    if prover.requires_orchard_proof() {
        prover = prover
            .create_orchard_proof(
                crate::system_rng(),
                proving_key(orchard::ValuePool::Orchard),
            )
            .unwrap();
    }
    if prover.requires_ironwood_proof() {
        prover = prover
            .create_ironwood_proof(
                crate::system_rng(),
                proving_key(orchard::ValuePool::Ironwood),
            )
            .unwrap();
    }
    let proved = prover.finish();
    assert_eq!(
        crate::pczt_txid::pczt_txid(&proved.clone().serialize().unwrap()).unwrap(),
        txid,
        "proofs do not change it"
    );

    let usk = st.test_account().unwrap().usk().clone();
    let mut signer = pczt::roles::signer::Signer::new(proved, st.network().network_type()).unwrap();
    <zcash_client_backend::data_api::testing::orchard::OrchardPoolTester as zcash_client_backend::data_api::testing::pool::ShieldedPoolTester>::apply_signatures_to_pczt(&mut signer, &usk).unwrap();
    let extracted = st
        .extract_and_store_transaction_from_pczt(signer.finish())
        .expect("the proved and signed sweep extracts");
    assert_eq!(
        *extracted.as_ref(),
        txid,
        "the transaction finally built has the id read at creation"
    );
}
