//! Spending an account's post-quantum coins.
//!
//! The user's sends, `zcashlc_propose_transfer` and `zcashlc_propose_transfer_from_uri`, propose
//! under [`user_send_spend_policy`], which spends the account's post-quantum coins once its shielded
//! funds do not cover a payment. Creating such a transaction needs the account's seed, which signs
//! the post-quantum inputs. No other proposal spends them: not shielding, not the migration lanes
//! and not send-max.
//!
//! The wallets are `zcash_client_backend`'s synthetic test wallets on [`nu8_network`], a regtest
//! network, whose test account is derived from [`TestState::test_seed`]. Their post-quantum
//! receivers are provisioned, so the keys of the receivers are registered.

use std::convert::Infallible;

use sapling::prover::mock::{MockOutputProver, MockSpendProver};
use secrecy::{ExposeSecret, SecretVec};
use transparent::{
    address::TransparentAddress,
    bundle::{OutPoint, TxOut, pq},
};
use zcash_address::ZcashAddress;
use zcash_client_backend::{
    data_api::{
        Account as _, CoinbaseFilter, InputSource as _, MaxSpendMode, WalletRead as _,
        WalletTest as _, WalletWrite as _,
        testing::{AddressType, TestBuilder, TestState},
        wallet::{
            ConfirmationsPolicy, create_proposed_transactions,
            pq_transfer::{PqTransferAmount, PqTransferSources},
            propose_shielding,
        },
    },
    proposal::MaxTransactionSize,
    wallet::{OvkPolicy, WalletTransparentOutput},
    zip321::{Payment, TransactionRequest},
};
use zcash_client_sqlite::{
    AccountUuid, ReceivedNoteId,
    testing::{
        BlockCache,
        db::{TestDb, TestDbFactory},
    },
};
use zcash_keys::{address::Address, keys::transparent::pq::PqKeyIndex};
use zcash_primitives::{block::BlockHash, transaction::TxId};
use zcash_protocol::{
    ShieldedPool, consensus::BlockHeight, local_consensus::LocalNetwork, memo::MemoBytes,
    value::Zatoshis,
};

use super::{
    provision_pq_receivers,
    signer::{PqSignerError, pq_signer},
    spending_keys,
};
use crate::{
    error_report::{ClassifiedError, ErrorKind},
    pool_selection::{TransferProposal, TransferRequest, propose_transfer, user_send_spend_policy},
    size_bound::TransactionSizeBound,
    test_networks::nu8_network,
};

type TestWallet = TestState<BlockCache, TestDb, LocalNetwork>;

type TestProposal = TransferProposal<ReceivedNoteId>;

/// Received funds need ten confirmations under the default confirmations policy.
const CONFIRMATIONS: usize = 10;

/// The value of the post-quantum coin the fixture wallets receive.
const PQ_COIN: Zatoshis = Zatoshis::const_from_u64(100_000);

/// The value of the legacy transparent coin the fixture wallets receive.
const LEGACY_COIN: Zatoshis = Zatoshis::const_from_u64(200_000);

/// An Orchard balance too small to pay [`PAYMENT`] on its own.
const SMALL_ORCHARD: Zatoshis = Zatoshis::const_from_u64(10_000);

/// An Orchard balance that pays [`PAYMENT`] with room to spare.
const LARGE_ORCHARD: Zatoshis = Zatoshis::const_from_u64(500_000);

/// What the transfers here pay.
const PAYMENT: Zatoshis = Zatoshis::const_from_u64(50_000);

/// The transaction the fixture post-quantum coin is the first output of.
const PQ_COIN_TXID: [u8; 32] = [9; 32];

/// The transaction the fixture legacy transparent coin is the first output of.
const LEGACY_COIN_TXID: [u8; 32] = [7; 32];

const PROPOSE_CONTEXT: &str = "propose_transfer";

const CREATE_CONTEXT: &str = "create_proposed_transactions";

/// What a fixture wallet's account holds.
struct Funds {
    /// The value of the one Orchard note.
    orchard: Zatoshis,
    /// Whether the account holds a post-quantum coin of [`PQ_COIN`].
    pq_coin: Holding,
    /// Whether the account holds a legacy transparent coin of [`LEGACY_COIN`].
    legacy_coin: Holding,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Holding {
    Held,
    NotHeld,
}

fn pq_outpoint() -> OutPoint {
    OutPoint::new(PQ_COIN_TXID, 0)
}

fn legacy_outpoint() -> OutPoint {
    OutPoint::new(LEGACY_COIN_TXID, 0)
}

fn account_seed(st: &TestWallet) -> SecretVec<u8> {
    SecretVec::new(
        st.test_seed()
            .expect("the test account has a seed")
            .expose_secret()
            .clone(),
    )
}

fn account(st: &TestWallet) -> AccountUuid {
    st.test_account().unwrap().id()
}

/// A wallet on [`nu8_network`] whose account holds `funds`, every coin with enough confirmations
/// to be spent, and whose post-quantum receivers are provisioned.
fn wallet(funds: Funds) -> TestWallet {
    let mut st = TestBuilder::new()
        .with_data_store_factory(TestDbFactory::default())
        .with_block_cache(BlockCache::new())
        .with_network(nu8_network())
        .with_account_from_sapling_activation(BlockHash([0; 32]))
        .build();
    let orchard = orchard::keys::FullViewingKey::from(
        st.test_account()
            .unwrap()
            .usk()
            .orchard()
            .expect("a seed-derived key holds Orchard"),
    );
    let (first, _, _) =
        st.generate_next_block(&orchard, AddressType::DefaultExternal, funds.orchard);
    for _ in 0..CONFIRMATIONS {
        st.generate_empty_block();
    }
    let tip = st.latest_cached_block().unwrap().height();
    st.scan_cached_blocks(
        first,
        usize::try_from(u32::from(tip) - u32::from(first) + 1).unwrap(),
    );

    let account = account(&st);
    let seed = account_seed(&st);
    provision_pq_receivers(st.wallet_mut().db_mut(), account, seed).unwrap();
    if funds.pq_coin == Holding::Held {
        store_pq_coin(&mut st, first);
    }
    if funds.legacy_coin == Holding::Held {
        store_legacy_coin(&mut st, first);
    }
    st
}

/// Stores a coin of [`PQ_COIN`], mined at `height`, that pays the account's post-quantum receiver
/// at key index 0, in a transaction the wallet knows is not a coinbase transaction.
fn store_pq_coin(st: &mut TestWallet, height: BlockHeight) {
    let receiver = st
        .wallet()
        .get_pq_receiver_for_index(account(st), PqKeyIndex::ZERO)
        .unwrap()
        .expect("the receivers are provisioned");
    let coin = pq::Output::new(
        PQ_COIN,
        pq::Scheme::from_byte(receiver.scheme().to_u8()),
        pq::Commitment::from_bytes(*receiver.commitment()),
    );
    let output = WalletTransparentOutput::from_pq_parts(
        pq_outpoint(),
        coin,
        receiver,
        Some(height),
        None,
        None,
        None,
    )
    .expect("the coin pays its receiver");
    st.wallet_mut()
        .put_received_transparent_utxo(&output)
        .unwrap();
    // A UTXO query does not say whether the coin's transaction is a coinbase transaction, and
    // librustzcash spends a post-quantum coin that might be one only once it is mature. The
    // transaction's position in its block, after the first, is what tells the wallet otherwise.
    st.wallet_mut()
        .conn_mut()
        .execute(
            "UPDATE transactions SET tx_index = 1 WHERE txid = ?",
            [PQ_COIN_TXID.as_slice()],
        )
        .unwrap();
}

/// Stores a coin of [`LEGACY_COIN`], mined at `height`, that pays a legacy transparent receiver of
/// the account.
fn store_legacy_coin(st: &mut TestWallet, height: BlockHeight) {
    let address = *st
        .wallet()
        .get_transparent_receivers(account(st), false, false)
        .unwrap()
        .keys()
        .find_map(|receiver| receiver.legacy())
        .expect("the account has a legacy transparent receiver");
    let output = WalletTransparentOutput::from_parts(
        legacy_outpoint(),
        TxOut::new(LEGACY_COIN, address.script().into()),
        Some(height),
        None,
        None,
        None,
    )
    .expect("a P2PKH output has an address");
    st.wallet_mut()
        .put_received_transparent_utxo(&output)
        .unwrap();
}

/// A transparent address that belongs to nobody in the test wallet.
fn recipient() -> ZcashAddress {
    Address::Transparent(TransparentAddress::PublicKeyHash([3; 20]))
        .to_zcash_address(&nu8_network())
}

/// [`propose_transfer`] of `value` to [`recipient`] from the test account under `spend_policy`, as
/// the FFI proposes it for an account that is not on a Ledger device.
fn propose(
    st: &mut TestWallet,
    spend_policy: zcash_client_backend::data_api::wallet::input_selection::SpendPolicy,
    value: Zatoshis,
) -> Result<TestProposal, ClassifiedError> {
    let account = account(st);
    let network = *st.network();
    let request = TransferRequest {
        payments: TransactionRequest::new(vec![Payment::without_memo(recipient(), value)]).unwrap(),
        spend_policy,
        split_policy: crate::change_split_policy(None),
        confirmations_policy: ConfirmationsPolicy::default(),
        size_bound: TransactionSizeBound::CONSENSUS,
    };
    propose_transfer(st.wallet_mut(), &network, account, request, PROPOSE_CONTEXT)
}

/// Creates the transactions of `proposal` with the test account's spending key and, when it is
/// given, `seed`, as `zcashlc_create_proposed_transactions` does, with mock Sapling provers.
fn create(
    st: &mut TestWallet,
    proposal: &TestProposal,
    seed: Option<SecretVec<u8>>,
) -> Result<TxId, ClassifiedError> {
    let network = *st.network();
    let usk = st.test_account().unwrap().usk().clone();
    let keys = spending_keys(st.wallet(), usk, seed)
        .expect("the spending key and seed are the test account's");
    let clock = st.clock().clone();
    create_proposed_transactions::<_, _, Infallible, _, Infallible, _>(
        st.wallet_mut(),
        &network,
        &clock,
        &mut crate::system_rng(),
        &MockSpendProver,
        &MockOutputProver,
        &keys,
        OvkPolicy::Sender,
        proposal,
        None,
    )
    .map(|txids| txids.head)
    .map_err(|e| ClassifiedError::classify(CREATE_CONTEXT, &e))
}

/// The outpoints of the transparent inputs of every step of `proposal`.
fn transparent_inputs<N>(
    proposal: &zcash_client_backend::proposal::Proposal<
        zcash_client_backend::fees::StandardFeeRule,
        N,
    >,
) -> Vec<OutPoint> {
    proposal
        .steps()
        .iter()
        .flat_map(|step| step.transparent_inputs())
        .map(|input| input.outpoint().clone())
        .collect()
}

/// The number of shielded notes the first step of `proposal` spends.
fn shielded_notes(proposal: &TestProposal) -> usize {
    proposal
        .steps()
        .first()
        .shielded_inputs()
        .map_or(0, |inputs| inputs.notes().len())
}

/// The coin at `outpoint`, if the wallet can spend it in the block after its chain tip.
fn unspent(st: &TestWallet, outpoint: &OutPoint) -> Option<WalletTransparentOutput<AccountUuid>> {
    let target = crate::transparent_target_height(st.wallet()).unwrap();
    st.wallet()
        .get_unspent_transparent_output(outpoint, target)
        .unwrap()
}

// Proposing

/// With too little Orchard to pay, the transfer spends the Orchard note first and the post-quantum
/// coin for the shortfall. Upstream's selector keeps the shielded notes it selected first when it
/// adds post-quantum coins, so the Orchard note is spent even though the coin would cover the
/// payment and its fee on its own.
#[test]
fn transfer_falls_back_to_pq_coins_after_shielded_funds() {
    let mut st = wallet(Funds {
        orchard: SMALL_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });

    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();

    assert_eq!(transparent_inputs(&proposal), [pq_outpoint()]);
    assert_eq!(
        shielded_notes(&proposal),
        1,
        "the Orchard note is spent first"
    );
    let fee = proposal.steps().first().balance().fee_required();
    assert!(
        (PAYMENT + fee).is_some_and(|needed| needed <= PQ_COIN),
        "the post-quantum coin alone covers the payment and its fee"
    );
}

/// With enough Orchard to pay, the transfer spends no post-quantum coin.
#[test]
fn transfer_prefers_shielded_funds() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });

    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();

    assert_eq!(transparent_inputs(&proposal), []);
    assert_eq!(shielded_notes(&proposal), 1);
}

/// For an account with no post-quantum coin, the fallback changes nothing: the same proposal when
/// Orchard pays, and the same shortfall when it does not. The account's legacy transparent coin is
/// spent under neither policy.
#[test]
fn fallback_policy_leaves_account_without_pq_coins_unchanged() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::NotHeld,
        legacy_coin: Holding::Held,
    });
    let encoded = |proposal: &TestProposal| {
        prost::Message::encode_to_vec(
            &zcash_client_backend::proto::proposal::Proposal::from_standard_proposal(proposal),
        )
    };

    let default = propose(&mut st, Default::default(), PAYMENT).unwrap();
    let fallback = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();

    assert_eq!(encoded(&fallback), encoded(&default));
    assert_eq!(transparent_inputs(&fallback), []);

    // More than the Orchard note, and less than the Orchard note and the legacy coin together.
    let too_much = Zatoshis::const_from_u64(600_000);
    let default = propose(&mut st, Default::default(), too_much).unwrap_err();
    let fallback = propose(&mut st, user_send_spend_policy(), too_much).unwrap_err();

    assert_eq!(fallback.kind(), ErrorKind::InsufficientFunds);
    assert_eq!(fallback.kind(), default.kind());
    assert_eq!(fallback.amounts(), default.amounts());
}

// Creating

/// The error kind is part of the FFI contract the Swift layer reads.
#[test]
fn the_seed_required_kind_is_37() {
    assert_eq!(ErrorKind::QuantumSafeSeedRequired as u32, 37);
}

/// Without the seed, creating a transaction that spends a post-quantum coin fails with its own
/// kind, and stores nothing.
#[test]
fn creating_a_pq_spend_without_seed_is_seed_required() {
    let mut st = wallet(Funds {
        orchard: SMALL_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });
    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();
    let history = st.wallet().get_tx_history().unwrap().len();

    let refused = create(&mut st, &proposal, None).unwrap_err();

    assert_eq!(refused.kind(), ErrorKind::QuantumSafeSeedRequired);
    assert_eq!(
        st.wallet().get_tx_history().unwrap().len(),
        history,
        "no transaction is stored"
    );
    assert!(
        unspent(&st, &pq_outpoint()).is_some(),
        "the coin is unspent"
    );
}

/// With the seed, the transaction is signed and stored, and it spends the post-quantum coin.
#[test]
fn creating_a_pq_spend_with_seed_signs_and_stores() {
    let mut st = wallet(Funds {
        orchard: SMALL_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });
    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();
    let seed = account_seed(&st);

    let txid = create(&mut st, &proposal, Some(seed)).unwrap();

    let tx = st
        .wallet()
        .get_transaction(txid)
        .unwrap()
        .expect("the transaction is stored");
    let spent = tx
        .transparent_bundle()
        .expect("the transaction spends a transparent coin")
        .pq_inputs()
        .iter()
        .map(|input| input.prevout().clone())
        .collect::<Vec<_>>();
    assert_eq!(spent, [pq_outpoint()]);
    assert!(
        unspent(&st, &pq_outpoint()).is_none(),
        "the wallet counts the coin as spent"
    );
}

/// Each key origin librustzcash lists for the account derives, from the account's seed, the key it
/// is listed with, and a spend of the account's post-quantum coin with the signer built from those
/// origins succeeds. `SeedPqSigner` offers no read of its registered set, so the spend is the proof
/// that the origins were registered.
#[test]
fn the_signer_built_from_the_listed_origins_signs_a_post_quantum_spend() {
    let mut st = wallet(Funds {
        orchard: SMALL_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });
    let account = account(&st);
    let listed = st.wallet().get_pq_spending_key_origins(account).unwrap();
    assert!(!listed.is_empty(), "provisioning registered key origins");

    let signer = pq_signer(st.wallet(), account, account_seed(&st))
        .expect("the account's own seed builds the signer");
    for (public_key, origin) in &listed {
        assert!(
            signer.public_key(origin).unwrap() == *public_key,
            "the seed derives the listed key at its origin"
        );
    }

    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();
    let seed = account_seed(&st);
    let txid = create(&mut st, &proposal, Some(seed)).unwrap();
    let tx = st.wallet().get_transaction(txid).unwrap().unwrap();
    let spent = tx
        .transparent_bundle()
        .unwrap()
        .pq_inputs()
        .iter()
        .map(|input| input.prevout().clone())
        .collect::<Vec<_>>();
    assert_eq!(spent, [pq_outpoint()]);
}

/// A seed that is not the account's is refused before anything is derived, and the error that
/// crosses the FFI names the mismatch without the seed.
#[test]
fn a_signer_for_another_seed_is_refused() {
    let st = wallet(Funds {
        orchard: SMALL_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });
    let usk = st.test_account().unwrap().usk().clone();
    let another_seed = [0x5A; 32];

    let refused = spending_keys(
        st.wallet(),
        usk,
        Some(SecretVec::new(another_seed.to_vec())),
    )
    .err()
    .expect("another seed is refused");

    assert!(matches!(refused, PqSignerError::SeedMismatch));
    let reported = refused.into_ffi_error(CREATE_CONTEXT);
    let classified = reported
        .downcast_ref::<ClassifiedError>()
        .expect("the mismatch is classified");
    assert_eq!(classified.kind(), ErrorKind::QuantumSafeSeedMismatch);
    assert!(!format!("{reported:?}").contains(&hex::encode(another_seed)));
}

// The history of a move

/// The `v_transactions` columns that tell a move to Quantum Safe from a payment.
struct HistoryRow {
    balance_delta: i64,
    fee_paid: i64,
    pq_received: i64,
    pq_spent: i64,
    sent_note_count: i64,
}

fn history_row(st: &TestWallet, txid: TxId) -> HistoryRow {
    st.wallet()
        .conn()
        .query_row(
            "SELECT account_balance_delta, fee_paid, pq_received, pq_spent, sent_note_count FROM v_transactions WHERE txid = ?",
            [txid.as_ref().as_slice()],
            |row| {
                Ok(HistoryRow {
                    balance_delta: row.get(0)?,
                    fee_paid: row.get(1)?,
                    pq_received: row.get(2)?,
                    pq_spent: row.get(3)?,
                    sent_note_count: row.get(4)?,
                })
            },
        )
        .unwrap()
}

/// A stored move to Quantum Safe reads in `v_transactions` as value that arrived at the account's
/// own post-quantum address, spent no post-quantum coin, and cost the account nothing but the fee.
///
/// `sent_note_count` does not tell a move from a payment: the move's one output is a sent note to
/// the account's own address, so the count is 1. The balance delta does: it is the negated fee,
/// where a payment to someone else also moves the payment out of the account.
#[test]
fn a_stored_move_reads_as_a_move_in_history() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::NotHeld,
        legacy_coin: Holding::NotHeld,
    });
    let network = *st.network();
    let sources = PqTransferSources::new(
        None,
        None,
        Some(PqTransferAmount::All(MaxSpendMode::MaxSpendable)),
        None,
    );
    let proposal = crate::quantum_safe::propose_move(
        st.wallet(),
        &network,
        account(&st),
        sources,
        ConfirmationsPolicy::default(),
    )
    .unwrap();
    let seed = account_seed(&st);

    let txid = create(&mut st, &proposal, Some(seed)).unwrap();

    let row = history_row(&st, txid);
    assert!(
        row.pq_received > 0,
        "the move arrives at the account's post-quantum address"
    );
    assert_eq!(row.pq_spent, 0);
    assert_eq!(
        row.sent_note_count, 1,
        "the move's output is a sent note to the account itself"
    );
    assert_eq!(
        row.balance_delta, -row.fee_paid,
        "only the fee leaves the account"
    );
}

/// A payment to someone else has a sent note, which is what keeps it from reading as a move.
#[test]
fn a_payment_reads_with_a_sent_note_in_history() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::NotHeld,
        legacy_coin: Holding::NotHeld,
    });
    let proposal = propose(&mut st, user_send_spend_policy(), PAYMENT).unwrap();

    let txid = create(&mut st, &proposal, None).unwrap();

    let row = history_row(&st, txid);
    assert_eq!(row.pq_received, 0);
    assert!(row.sent_note_count > 0);
    assert!(
        row.balance_delta < -row.fee_paid,
        "the payment leaves the account too"
    );
}

// The other proposers

/// Shielding proposes from the account's legacy receivers, so its transparent inputs are the
/// legacy coin and never the post-quantum coin the account also holds.
#[test]
fn shielding_never_spends_a_post_quantum_coin() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::Held,
    });
    let account = account(&st);
    let network = *st.network();
    let policy = ConfirmationsPolicy::default();
    let threshold = Zatoshis::const_from_u64(1);
    let target = crate::transparent_target_height(st.wallet()).unwrap();
    let balances = st
        .wallet()
        .get_transparent_balances(account, target, policy)
        .unwrap();
    let shieldable = crate::shieldable_values(st.wallet(), &balances, target, policy).unwrap();
    let sources = crate::legacy_receivers(&crate::shielding_sources(
        balances,
        &shieldable,
        None,
        threshold,
    ));
    let (change_strategy, input_selector) =
        crate::zip317_helper(Some(MemoBytes::empty()), crate::change_split_policy(None));

    let shielding = propose_shielding::<_, _, _, _, Infallible>(
        st.wallet_mut(),
        &network,
        &input_selector,
        &change_strategy,
        threshold,
        &sources,
        account,
        policy,
        CoinbaseFilter::AllTransparentOutputs,
        MaxTransactionSize::ZIP_273_DEFAULT,
        None,
    )
    .unwrap();

    assert_eq!(transparent_inputs(&shielding), [legacy_outpoint()]);
}

/// Shielding spends the legacy transparent coin alone, and neither migration lane spends a
/// transparent coin, though the account holds a spendable post-quantum coin.
#[test]
fn shielding_and_migration_never_spend_pq_coins() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::Held,
    });
    let account = account(&st);
    let network = *st.network();
    assert!(
        unspent(&st, &pq_outpoint()).is_some(),
        "the post-quantum coin is spendable"
    );

    // Shielding, as `zcashlc_propose_shielding` proposes it.
    let policy = ConfirmationsPolicy::default();
    let threshold = Zatoshis::const_from_u64(1);
    let target = crate::transparent_target_height(st.wallet()).unwrap();
    let balances = st
        .wallet()
        .get_transparent_balances(account, target, policy)
        .unwrap();
    let shieldable = crate::shieldable_values(st.wallet(), &balances, target, policy).unwrap();
    let sources = crate::legacy_receivers(&crate::shielding_sources(
        balances,
        &shieldable,
        None,
        threshold,
    ));
    let (change_strategy, input_selector) =
        crate::zip317_helper(Some(MemoBytes::empty()), crate::change_split_policy(None));
    let shielding = propose_shielding::<_, _, _, _, Infallible>(
        st.wallet_mut(),
        &network,
        &input_selector,
        &change_strategy,
        threshold,
        &sources,
        account,
        policy,
        CoinbaseFilter::AllTransparentOutputs,
        MaxTransactionSize::ZIP_273_DEFAULT,
        None,
    )
    .unwrap();
    assert_eq!(transparent_inputs(&shielding), [legacy_outpoint()]);

    // The Orchard-to-Ironwood turnstile.
    let turnstile =
        crate::migration_turnstile::propose_orchard_to_ironwood(st.wallet_mut(), &network, account)
            .unwrap();
    assert_eq!(transparent_inputs(&turnstile), []);

    // The immediate migration lane, `zcashlc_propose_send_max_transfer` with `OrchardMigrationSweep`.
    let lane = crate::propose_migration_sweep(
        st.wallet_mut(),
        &network,
        account,
        ShieldedPool::Orchard,
        recipient(),
        None,
        MaxSpendMode::MaxSpendable,
        policy,
        "propose_send_max_transfer",
    )
    .unwrap();
    assert_eq!(transparent_inputs(&lane), []);
}

/// The verified transparent balance is the legacy coin's value: the post-quantum coin the account
/// also holds is not transparent balance, though its receiver is among the wallet's receivers.
#[test]
fn verified_transparent_balance_leaves_out_post_quantum_coins() {
    let st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::Held,
    });
    let target = crate::transparent_target_height(st.wallet()).unwrap();
    assert!(
        st.wallet()
            .get_transparent_receivers(account(&st), true, false)
            .unwrap()
            .keys()
            .any(|receiver| !receiver.is_legacy()),
        "the wallet lists the post-quantum receiver"
    );

    let verified = crate::verified_legacy_transparent_value(
        st.wallet(),
        account(&st),
        target,
        ConfirmationsPolicy::default(),
    )
    .unwrap();

    assert_eq!(verified, LEGACY_COIN);
}

/// The user's send-max spends shielded funds only: it leaves the post-quantum coin behind.
#[test]
fn send_max_never_spends_pq_coins() {
    let mut st = wallet(Funds {
        orchard: LARGE_ORCHARD,
        pq_coin: Holding::Held,
        legacy_coin: Holding::NotHeld,
    });
    let account = account(&st);
    let network = *st.network();
    let request = crate::send_max::SendMaxRequest {
        pools: &crate::send_max::SEND_MAX_POOLS,
        mode: MaxSpendMode::MaxSpendable,
        recipient: recipient(),
        memo: None,
        confirmations_policy: ConfirmationsPolicy::default(),
        size_bound: TransactionSizeBound::CONSENSUS,
    };

    let proposal = crate::send_max::propose(
        st.wallet_mut(),
        &network,
        account,
        request,
        "propose_send_max_transfer",
    )
    .unwrap();

    assert_eq!(transparent_inputs(&proposal), []);
    assert_eq!(shielded_notes(&proposal), 1);
}
