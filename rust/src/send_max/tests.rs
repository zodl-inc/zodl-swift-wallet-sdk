//! Tests for [`super::propose`] and its failure classification.
//!
//! The wallet tests run against `zcash_client_backend`'s synthetic test wallet, so every
//! category a real wallet can reach is produced by a real proposal: insufficient funds, a memo
//! for a transparent or TEX recipient, a wallet that has not scanned, and a send-max of more
//! notes than fit in a block. A recipient with no payable receiver cannot be produced that way
//! (with the `orchard` feature enabled every unified address has one), so that category, and the
//! alternative forms the others can take, are covered with constructed errors.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;

use transparent::address::TransparentAddress;
use zcash_client_backend::data_api::{
    Account as _,
    spend_authority::AccountSpendAuthority,
    testing::{AddressType, FakeCompactOutput, TestBuilder, TestState},
};
use zcash_client_sqlite::{
    ReceivedNoteId,
    testing::{
        BlockCache,
        db::{TestDb, TestDbFactory},
    },
};
use zcash_keys::address::{Address, UnifiedAddress};
use zcash_primitives::block::BlockHash;
use zcash_protocol::{consensus::BlockHeight, local_consensus::LocalNetwork, value::Zatoshis};

use super::*;
use crate::error_report::Shortfall;

mod bounded;
mod migration_lanes;

/// A synthetic wallet with one account, as `zcash_client_backend`'s test harness builds it.
type TestWallet = TestState<BlockCache, TestDb, LocalNetwork>;

/// A send-max proposal over a [`TestWallet`].
type TestProposal = SendMaxProposal<ReceivedNoteId>;

/// The `context` the tests classify under.
const CONTEXT: &str = "propose_send_max_transfer";

/// The value of each note [`funded_wallet`] receives.
const NOTE_VALUE: u64 = 100_000;

/// The ZIP 317 fee of a single-transaction send-max whose inputs and output all fit in the
/// grace actions' minimum of one Orchard bundle: librustzcash's `MINIMUM_FEE`, the marginal fee
/// times the grace actions, so no fee literal is restated here.
fn minimum_fee() -> u64 {
    zcash_primitives::transaction::fees::zip317::MINIMUM_FEE.into_u64()
}

/// Received funds need ten confirmations under the default confirmations policy.
const CONFIRMATIONS: usize = 10;

/// A wallet on the default test network that has scanned nothing.
fn unscanned_wallet() -> TestWallet {
    TestBuilder::new()
        .with_data_store_factory(TestDbFactory::default())
        .with_block_cache(BlockCache::new())
        .with_account_from_sapling_activation(BlockHash([0; 32]))
        .build()
}

fn orchard_fvk(st: &TestWallet) -> orchard::keys::FullViewingKey {
    orchard::keys::FullViewingKey::from(
        st.test_account()
            .unwrap()
            .usk()
            .orchard()
            .expect("fixture Orchard key"),
    )
}

/// Mines `count` empty blocks.
fn mine_empty_blocks(st: &mut TestWallet, count: usize) {
    for _ in 0..count {
        st.generate_empty_block();
    }
}

/// Scans every cached block from `from` to the tip.
fn scan_from(st: &mut TestWallet, from: BlockHeight) {
    let tip = st.latest_cached_block().unwrap().height();
    st.scan_cached_blocks(
        from,
        usize::try_from(u32::from(tip) - u32::from(from) + 1).unwrap(),
    );
}

/// A wallet holding one spendable Orchard note of each value in `values`. With no values, the
/// wallet has scanned one empty block, so it knows the chain tip.
fn wallet_with_orchard_notes(values: &[u64]) -> TestWallet {
    let mut st = unscanned_wallet();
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
    mine_empty_blocks(&mut st, CONFIRMATIONS);
    scan_from(&mut st, first);
    st
}

/// A wallet whose only funds are one spendable Orchard note of [`NOTE_VALUE`].
fn funded_wallet() -> TestWallet {
    wallet_with_orchard_notes(&[NOTE_VALUE])
}

#[test]
fn watch_only_funds_are_visible_but_never_selected_without_declared_authority() {
    let mut st = funded_wallet();
    let account = st.test_account().unwrap().id();
    let authority = SpendAuthority::none();
    let summary = st
        .wallet()
        .get_wallet_summary(ConfirmationsPolicy::default(), &authority)
        .unwrap()
        .unwrap();
    let balance = &summary.account_balances()[&account];
    assert_eq!(
        balance.watch_only_value(),
        Zatoshis::const_from_u64(NOTE_VALUE)
    );
    assert_eq!(balance.spendable_value(), Zatoshis::ZERO);
    assert_eq!(balance.total(), Zatoshis::const_from_u64(NOTE_VALUE));
    let network = *st.network();
    let request = user_send_max(external_recipient(&st), None);
    assert!(
        propose(
            st.wallet_mut(),
            &network,
            account,
            request,
            CONTEXT,
            &authority
        )
        .is_err()
    );
}

#[test]
fn explicit_pool_authority_can_be_revoked_without_supplying_a_spending_key() {
    let mut st = funded_wallet();
    let account = st.test_account().unwrap().id();
    let authority = SpendAuthority::new(HashMap::from([(
        account,
        AccountSpendAuthority::for_pools(BTreeSet::from([zcash_protocol::PoolType::Shielded(
            ShieldedPool::Orchard,
        )])),
    )]));
    let network = *st.network();
    let request = user_send_max(external_recipient(&st), None);
    assert!(
        propose(
            st.wallet_mut(),
            &network,
            account,
            request,
            CONTEXT,
            &authority
        )
        .is_ok()
    );
    let revoked = SpendAuthority::none();
    let summary = st
        .wallet()
        .get_wallet_summary(ConfirmationsPolicy::default(), &revoked)
        .unwrap()
        .unwrap();
    assert_eq!(
        summary.account_balances()[&account].spendable_value(),
        Zatoshis::ZERO
    );
    assert_eq!(
        summary.account_balances()[&account].watch_only_value(),
        Zatoshis::const_from_u64(NOTE_VALUE)
    );
}

/// The transparent receiver of an account outside the test wallet.
const OUTSIDE_TRANSPARENT: [u8; 20] = [7; 20];

/// An Orchard-only unified address that belongs to nobody in the test wallet.
fn external_recipient(st: &TestWallet) -> ZcashAddress {
    let key = orchard::keys::SpendingKey::from_bytes([9; 32]).unwrap();
    let address =
        orchard::keys::FullViewingKey::from(&key).address_at(0u32, orchard::keys::Scope::External);
    let ua = UnifiedAddress::from_receivers(Some(address), None, None, None, None)
        .expect("an Orchard receiver");
    Address::from(ua).to_zcash_address(st.network())
}

/// A transparent P2PKH address that belongs to nobody in the test wallet.
fn transparent_recipient(st: &TestWallet) -> ZcashAddress {
    Address::Transparent(TransparentAddress::PublicKeyHash(OUTSIDE_TRANSPARENT))
        .to_zcash_address(st.network())
}

/// A ZIP 320 (TEX) address that belongs to nobody in the test wallet.
fn tex_recipient(st: &TestWallet) -> ZcashAddress {
    Address::Tex(OUTSIDE_TRANSPARENT).to_zcash_address(st.network())
}

fn memo() -> Option<MemoBytes> {
    Some(MemoBytes::from_bytes(b"gift").unwrap())
}

/// The user's Send Max: every shielded pool, only what is spendable now.
fn user_send_max(recipient: ZcashAddress, memo: Option<MemoBytes>) -> SendMaxRequest {
    SendMaxRequest {
        pools: &SEND_MAX_POOLS,
        mode: MaxSpendMode::MaxSpendable,
        recipient,
        memo,
        confirmations_policy: ConfirmationsPolicy::default(),
        size_bound: TransactionSizeBound::CONSENSUS,
    }
}

/// [`propose`] against the test wallet's account.
fn propose_max(
    st: &mut TestWallet,
    request: SendMaxRequest,
) -> Result<TestProposal, ClassifiedError> {
    let account = st.test_account().unwrap().id();
    let network = *st.network();
    let authority = st.full_spend_authority();
    propose(
        st.wallet_mut(),
        &network,
        account,
        request,
        CONTEXT,
        &authority,
    )
}

/// The classification of a send-max the wallet refuses.
fn refusal(st: &mut TestWallet, request: SendMaxRequest) -> ClassifiedError {
    propose_max(st, request).expect_err("the send-max is refused")
}

/// The fee of all of a proposal's transactions together.
fn total_fee(proposal: &TestProposal) -> Zatoshis {
    proposal
        .steps()
        .iter()
        .map(|step| step.balance().fee_required())
        .sum::<Option<Zatoshis>>()
        .expect("fees are in range")
}

/// The total a proposal pays to its recipients, across all of its steps.
fn payment_total(proposal: &TestProposal) -> Zatoshis {
    proposal
        .steps()
        .iter()
        .map(|step| {
            step.transaction_request()
                .total()
                .expect("payments are in range")
                .unwrap_or(Zatoshis::ZERO)
        })
        .sum::<Option<Zatoshis>>()
        .expect("payments are in range")
}

/// The number of notes a proposal spends, across all of its steps.
fn spent_note_count(proposal: &TestProposal) -> usize {
    proposal
        .steps()
        .iter()
        .filter_map(|step| step.shielded_inputs())
        .flat_map(|inputs| inputs.notes().iter().map(|note| *note.internal_note_id()))
        .collect::<BTreeSet<_>>()
        .len()
}

/// Every message names the call site and carries none of the values involved.
fn assert_redacted(e: &ClassifiedError, values: &[&str]) {
    let rendered = e.to_string();
    assert!(
        rendered.starts_with("propose_send_max_transfer: "),
        "{rendered}"
    );
    for value in values {
        assert!(!rendered.contains(value), "{rendered} contains {value}");
    }
}

// Proposals

#[test]
fn send_max_pays_the_whole_balance_less_the_fee() {
    let mut st = funded_wallet();
    let recipient = external_recipient(&st);

    let max = propose_max(&mut st, user_send_max(recipient, None)).expect("proposes the send-max");

    assert_eq!(u64::from(total_fee(&max)), minimum_fee());
    assert_eq!(u64::from(payment_total(&max)), NOTE_VALUE - minimum_fee());
    assert_eq!(spent_note_count(&max), 1);
}

// Error classification, against a wallet

#[test]
fn a_wallet_with_nothing_spendable_is_insufficient_funds() {
    let mut st = wallet_with_orchard_notes(&[]);
    let recipient = external_recipient(&st);

    let e = refusal(&mut st, user_send_max(recipient, None));

    assert_eq!(e.kind(), ErrorKind::InsufficientFunds);
    assert_eq!(e.amounts().map(|s| s.available), Some(Zatoshis::ZERO));
}

/// A balance the fee would consume entirely is refused by input selection with
/// `InsufficientFunds`, carrying the balance and the fee plus one zatoshi.
#[test]
fn a_balance_that_does_not_exceed_the_fee_is_insufficient_funds() {
    const BELOW_FEE: u64 = 9_000;
    let mut st = wallet_with_orchard_notes(&[BELOW_FEE]);
    let recipient = external_recipient(&st);

    let e = refusal(&mut st, user_send_max(recipient, None));

    assert_eq!(e.kind(), ErrorKind::InsufficientFunds);
    assert_eq!(
        e.amounts(),
        Some(Shortfall {
            available: Zatoshis::const_from_u64(BELOW_FEE),
            required: Zatoshis::const_from_u64(minimum_fee() + 1),
        })
    );
    assert_redacted(&e, &["9000", &(minimum_fee() + 1).to_string()]);
}

#[test]
fn a_memo_to_a_transparent_recipient_is_rejected() {
    let mut st = funded_wallet();
    let recipient = transparent_recipient(&st);
    let encoded = recipient.encode();

    let e = refusal(&mut st, user_send_max(recipient, memo()));

    assert_eq!(e.kind(), ErrorKind::TransparentMemo);
    assert_redacted(&e, &[&encoded, "gift"]);
}

#[test]
fn a_memo_to_a_tex_recipient_is_rejected() {
    let mut st = funded_wallet();
    let recipient = tex_recipient(&st);
    let encoded = recipient.encode();

    let e = refusal(&mut st, user_send_max(recipient, memo()));

    assert_eq!(e.kind(), ErrorKind::TransparentMemo);
    assert_redacted(&e, &[&encoded, "gift"]);
}

#[test]
fn a_wallet_that_has_not_scanned_requires_sync() {
    let mut st = unscanned_wallet();
    let recipient = external_recipient(&st);

    let e = refusal(&mut st, user_send_max(recipient, None));

    assert_eq!(e.kind(), ErrorKind::ScanRequired);
}

/// More Orchard notes than one transaction can spend within the block size limit (an Orchard
/// action with its signature and its share of the proof is a little over 3 kB, so a 2 MB block
/// holds about 630 of them).
const TOO_MANY_NOTES: usize = 700;

/// Notes per block when receiving [`TOO_MANY_NOTES`], to keep the chain short.
const NOTES_PER_BLOCK: usize = 50;

/// Receives `count` Orchard notes, each worth more than the marginal fee it costs to spend, at
/// most [`NOTES_PER_BLOCK`] to a block, and returns the height of the first block.
fn receive_many_orchard_notes(st: &mut TestWallet, count: usize) -> BlockHeight {
    let output = FakeCompactOutput::new(
        orchard_fvk(st),
        AddressType::DefaultExternal,
        Zatoshis::const_from_u64(minimum_fee()),
    );
    let mut remaining = count;
    let mut first = None;
    while remaining > 0 {
        let in_block = remaining.min(NOTES_PER_BLOCK);
        let height = st
            .generate_next_block_multi(&vec![output.clone(); in_block])
            .0;
        first.get_or_insert(height);
        remaining -= in_block;
    }
    first.expect("at least one note")
}

/// A wallet holding `count` spendable Orchard notes, as [`receive_many_orchard_notes`] receives
/// them.
fn wallet_with_note_count(count: usize) -> TestWallet {
    let mut st = unscanned_wallet();
    let first = receive_many_orchard_notes(&mut st, count);
    mine_empty_blocks(&mut st, CONFIRMATIONS);
    scan_from(&mut st, first);
    st
}

/// A wallet holding [`TOO_MANY_NOTES`] spendable Orchard notes.
fn wallet_with_too_many_notes() -> TestWallet {
    wallet_with_note_count(TOO_MANY_NOTES)
}

/// A send-max that would spend more notes than fit in a block is refused when it is proposed,
/// not only once its transaction is built.
#[test]
fn a_send_max_of_too_many_notes_is_too_large() {
    let mut st = wallet_with_too_many_notes();
    let recipient = external_recipient(&st);

    let e = refusal(&mut st, user_send_max(recipient, None));

    assert_eq!(e.kind(), ErrorKind::TransactionTooLarge);
    assert_eq!(e.amounts(), None);
    assert_redacted(&e, &["700"]);
}

// Error classification, of constructed `zcash_client_backend` errors. The categories
// `send_max::classify` shares with every other path are tested with the shared classifier in
// `error_report::tests`; an oversized proposal is covered end to end above.

/// A `zcash_client_backend` send-max failure with display-only type parameters.
type BackendError =
    DataApiError<String, Infallible, GreedyInputSelectorError, String, String, String>;

#[test]
fn an_unpayable_recipient_is_classified_as_unsupported() {
    let st = funded_wallet();
    let Address::Unified(ua) =
        Address::try_from_zcash_address(st.network(), external_recipient(&st))
            .expect("decodes the test address")
    else {
        unreachable!("the test recipient is a unified address");
    };

    let errors: [BackendError; 3] = [
        DataApiError::NoteSelection(GreedyInputSelectorError::UnsupportedAddress(ua.clone())),
        DataApiError::NoteSelection(GreedyInputSelectorError::UnsupportedTexAddress),
        DataApiError::NoSupportedReceivers(ua),
    ];

    for error in &errors {
        let e = classify(CONTEXT, error);
        assert_eq!(e.kind(), ErrorKind::NoSupportedReceivers, "{error:?}");
        assert_redacted(&e, &[&external_recipient(&st).encode()]);
    }
}

#[test]
fn sync_required_is_classified_as_scan_required() {
    let error: BackendError = DataApiError::ScanRequired;

    assert_eq!(classify(CONTEXT, &error).kind(), ErrorKind::ScanRequired);
}

/// Anything outside the send-max categories is classified as any other wallet error is, and
/// keeps no part of the backend's description.
#[test]
fn any_other_failure_is_classified_generally_and_redacted() {
    let error: BackendError = DataApiError::DataSource("the database is locked".to_owned());

    let e = classify(CONTEXT, &error);

    assert_eq!(e.kind(), ErrorKind::DataSourceFailed);
    assert_redacted(&e, &["locked"]);
}
