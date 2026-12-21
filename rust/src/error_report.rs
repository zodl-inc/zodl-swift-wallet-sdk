//! Classification and redaction of errors that cross the FFI boundary.
//!
//! Two audiences read a failure and they need different things. The WALLET needs to branch on
//! the condition -- "still syncing", "not enough spendable funds" -- so it gets a stable
//! discriminant plus, where the condition is quantitative, the amounts as typed values. An
//! ERROR REPORT pasted into a support ticket needs a string carrying no amount, address, note
//! identifier or txid. `ClassifiedError::classify` serves both from one match.
//!
//! Every message returned here is a constant written in this file. None is `Display` output of
//! the error being classified. For the four generic payloads (`DataSource`, `CommitmentTree`,
//! `NoteSelection`, `Change`) that is enforced by the type system rather than by review:
//! `classify` places no `Display` or `Debug` bound on those parameters, so by parametricity it
//! has no way to render them. The concrete payloads (`NoteId`, `UnifiedAddress`,
//! `TransparentAddress`, `Zatoshis`) could be rendered and are withheld by choice.
//!
//! The unredacted text is not discarded: call sites log it at `debug!`, where it stays on the
//! device.
//!
//! `Display` on `ClassifiedError` is what `zcashlc_last_error_message` returns, so the legacy
//! one-string path is redacted for these call sites too, not only the new report path.

use std::ffi::CString;
use std::fmt;
use std::os::raw::c_char;

use tracing::debug;
use zcash_client_backend::data_api::error::{Error as WalletError, PcztError};
use zcash_client_backend::data_api::wallet::input_selection::GreedyInputSelectorError;
use zcash_client_backend::fees::ChangeError;
use zcash_client_backend::proposal::ProposalError;
use zcash_client_backend::zip321::{PaymentError, Zip321Error};
use zcash_protocol::value::Zatoshis;
use zcash_protocol::zip218::ShieldedLimit;

/// The message of every [`ErrorKind::NoSupportedReceivers`] classification.
const NO_SUPPORTED_RECEIVERS_MESSAGE: &str =
    "the recipient address exposes no receiver this wallet can pay";

/// The message of a zero amount paid to a transparent output, which names neither the amount nor
/// the payment.
const ZERO_TRANSPARENT_OUTPUT_MESSAGE: &str = "a transparent output cannot carry a zero amount";

/// Stable discriminants for the conditions a wallet is expected to render itself rather than
/// show as an opaque error.
///
/// These values are part of the FFI contract and are read by `ZcashRustBackend`: append new
/// ones, never renumber existing ones.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// No classification applies, or the error did not come from a classified call site. The
    /// message carries no detail; consult the device log.
    Unclassified = 0,
    /// The wallet must finish scanning before this operation can succeed.
    ScanRequired = 1,
    /// The spendable balance does not cover the payment plus its fee. Amounts are reported
    /// alongside, not in the message.
    InsufficientFunds = 2,
    /// The requested amount is negative or out of the representable range, is below the
    /// smallest amount a post-quantum output may carry, or is zero for a recipient paid only
    /// through a transparent output (P2PKH, P2SH, TEX or a post-quantum-only unified address).
    InvalidAmount = 3,
    /// The recipient address could not be parsed, or is not one this wallet can pay.
    InvalidRecipient = 4,
    /// The memo was rejected (too long, or not valid for the recipient pool).
    InvalidMemo = 5,
    /// The payment request or payment URI was malformed.
    InvalidPaymentRequest = 6,
    /// No account matches the supplied identifier or spending key.
    AccountNotFound = 7,
    /// The account exists but cannot spend, so it cannot maintain an accurate balance.
    AccountCannotSpend = 8,
    /// A key required to spend an input of some pool is not available.
    KeyNotAvailable = 9,
    /// The recipient's unified address exposes no receiver this wallet can pay.
    NoSupportedReceivers = 10,
    /// The proposal is structurally valid but uses something this build does not support.
    ProposalNotSupported = 11,
    /// The transaction builder failed.
    BuilderFailed = 12,
    /// The wallet database failed.
    DataSourceFailed = 13,
    /// Input selection failed for a reason other than insufficient funds.
    NoteSelectionFailed = 14,
    /// Change selection failed.
    ChangeSelectionFailed = 15,
    /// The note commitment tree failed.
    CommitmentTreeFailed = 16,
    /// The proposal itself was rejected as invalid.
    ProposalInvalid = 17,
    /// A requested expiry height conflicts with the proposal's constraints.
    ExpiryHeightInvalid = 18,
    /// An amount computation overflowed or underflowed.
    BalanceOverflow = 19,
    /// A note being spent belongs to neither the internal nor the external viewing key.
    NoteMismatch = 20,
    /// The wallet has not scanned to a height it can anchor the transaction on: scan further,
    /// then retry.
    AnchorNotFound = 21,
    /// The transaction would exceed the relay limit of ZIP 273 or the size bound the caller
    /// passed. Raised when a proposal is made, and when its transactions are built under a size
    /// bound.
    TransactionTooLarge = 22,
    /// A memo was given for a recipient that cannot receive one, such as a transparent or
    /// ZIP 320 (TEX) address.
    TransparentMemo = 23,
    /// The account reached its gap limit of single-use addresses: earlier ones must be paid and
    /// confirmed before another can be issued.
    GapLimitReached = 24,
    /// The account is not derived from a seed (a Ledger, Keystone or view-only account), so no
    /// seed can derive its post-quantum receivers.
    QuantumSafeAccountNotSeedDerived = 25,
    /// The seed given for an account's post-quantum receivers is not the one the account was
    /// derived from. Nothing was derived.
    QuantumSafeSeedMismatch = 26,
    /// The account's post-quantum keys could not be set up or derived. From
    /// `zcashlc_provision_pq_receivers`: after librustzcash set up the receivers of the accounts the
    /// seed derives, the account still holds no receiver with a registered key at key index 0. From
    /// `zcashlc_create_proposed_transactions`: librustzcash refused to derive the key that signs for
    /// a post-quantum coin. It refuses only a seed outside the ZIP 32 length range, which the seed
    /// check refuses first as kind 26, so this kind is not expected on that path in practice.
    QuantumSafeDerivationRefused = 27,
    /// The wallet has no post-quantum receiver of the account left to issue an address from: the
    /// account's post-quantum receivers must be set up from its seed first.
    QuantumSafeReceiversNotProvisioned = 28,
    /// Every post-quantum receiver of the account's issue window is already used, so the wallet
    /// has none left to issue as the account's post-quantum address.
    QuantumSafeAddressWindowFull = 29,
    /// The account's post-quantum receiver at external index 0, which the move to Quantum Safe pays,
    /// is not stored in the wallet: set up the account's post-quantum receivers from its seed
    /// first.
    PqTransferNoReceiver = 30,
    /// The move to Quantum Safe leaves change, which returns as an Ironwood note, but the account
    /// has no Ironwood receiver to return it to.
    PqTransferNoIronwoodReceiver = 31,
    /// What the move to Quantum Safe would pay the account's post-quantum receiver, after the fee,
    /// is below the smallest amount a post-quantum output may carry.
    PqPaymentBelowDustThreshold = 32,
    /// A shielded source of the move to Quantum Safe cannot give the requested value, or, for a
    /// source that takes everything, holds notes that are not spendable yet.
    PqTransferInsufficientSource = 33,
    /// The move to Quantum Safe asked for an exact value from the legacy transparent source, which
    /// can give only everything.
    PqTransferExactLegacyUnsupported = 34,
    /// The move to Quantum Safe would leave legacy transparent funds behind that are worth moving.
    ShieldingIncomplete = 35,
    /// NU8 is not active at the next block, and the move to Quantum Safe needs a version 7
    /// transaction.
    IncompatibleTxVersion = 36,
    /// The transaction spends a post-quantum transparent coin, and no seed was given to sign it.
    QuantumSafeSeedRequired = 37,
    /// A transaction of a server's reply to a post-quantum history request cannot be parsed, or is
    /// longer than the largest block, so the reply is malformed. Nothing of it was stored.
    PqHistoryTransactionInvalid = 38,
    /// The transaction would exceed a shielded action limit of ZIP 218, so no block could include
    /// it. Paying in several smaller transactions, or consolidating small notes first, spends
    /// fewer notes in each.
    ShieldedActionLimitExceeded = 39,
}

/// The two amounts describing an [`ErrorKind::InsufficientFunds`] condition.
///
/// A struct rather than a `(Zatoshis, Zatoshis)` pair because both fields have the same type.
/// A positional pair can be swapped silently at either end of the FFI, and the resulting report
/// would tell the user they need less than they already hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// The balance that could actually be spent when the proposal was attempted. This can be
    /// below the balance the wallet is displaying, for instance while notes await confirmations.
    pub available: Zatoshis,
    /// What the payment needed, fee included.
    pub required: Zatoshis,
}

/// A failure that has been classified and stripped of sensitive detail.
///
/// Stored in `LAST_ERROR` as an `anyhow::Error`, which preserves the concrete type, so
/// `zcashlc_take_last_error_report` recovers the classification by downcast rather than by
/// parsing the message back out.
#[derive(Clone, Debug)]
pub struct ClassifiedError {
    /// The condition, for callers that branch rather than display.
    kind: ErrorKind,
    /// The redacted, constant text. Never interpolated from a value.
    message: &'static str,
    /// The FFI entry point this failure came from, as a short constant such as
    /// `"propose_transfer"`. It names the call site rather than describing the failure, and it
    /// is the prefix of the [`Display`](fmt::Display) rendering, which is what the legacy
    /// `zcashlc_last_error_message` path returns. It carries no wallet data, so it is safe to
    /// include in a report submitted off the device.
    context: &'static str,
    /// The amounts, set only for [`ErrorKind::InsufficientFunds`]. These reach the wallet as
    /// typed values and never enter `message`.
    amounts: Option<Shortfall>,
}

impl ClassifiedError {
    /// A classification that carries no amounts.
    ///
    /// `context` names the FFI entry point the failure came from, as a short constant such as
    /// `"propose_transfer"`; it prefixes the [`Display`](fmt::Display) rendering so a legacy
    /// one-string report still says WHERE the failure happened. `message` must be a constant,
    /// never interpolated from a value under attacker or wallet control. Both are
    /// `&'static str` so that neither can be built by `format!` from a runtime value.
    pub fn new(context: &'static str, kind: ErrorKind, message: &'static str) -> Self {
        Self {
            kind,
            message,
            context,
            amounts: None,
        }
    }

    /// An [`ErrorKind::InsufficientFunds`] classification, carrying its amounts out of band.
    pub fn insufficient_funds(
        context: &'static str,
        available: Zatoshis,
        required: Zatoshis,
    ) -> Self {
        Self {
            kind: ErrorKind::InsufficientFunds,
            message: "the spendable balance does not cover this payment and its fee",
            context,
            amounts: Some(Shortfall {
                available,
                required,
            }),
        }
    }

    /// Classifies a failure of the proposal itself, whether `zcash_client_backend` found it
    /// while proposing, while building, or when [`Proposal::check_transaction_size`] was called
    /// on a proposal directly.
    ///
    /// [`Proposal::check_transaction_size`]: zcash_client_backend::proposal::Proposal::check_transaction_size
    pub fn classify_proposal(context: &'static str, e: &ProposalError) -> Self {
        match e {
            // The wallet has not scanned to a height it can anchor the proposal on. It is the one
            // proposal failure the wallet treats as "scan further, then retry" rather than as a bad
            // request, so it gets its own kind instead of disappearing into `ProposalInvalid` —
            // the wallet used to recognise it by its upstream text, which redaction removes.
            ProposalError::AnchorNotFound(_) => Self::new(
                context,
                ErrorKind::AnchorNotFound,
                "the wallet has not scanned far enough to anchor this payment; retry once scanning catches up",
            ),
            // The input counts it carries describe the user's own wallet, but nothing in the
            // FFI contract reports them yet, and they stay out of the message regardless.
            ProposalError::TransactionTooLarge { .. } => Self::new(
                context,
                ErrorKind::TransactionTooLarge,
                "the transaction would exceed the size limit it was proposed under",
            ),
            ProposalError::Zip321(e) => Self::from_zip321_error(
                context,
                e,
                "the transaction proposal was rejected as invalid",
            ),
            // A post-quantum receiver is payable only by a version 7 transaction, and upstream
            // raises this once NU8 is active for a proposal pinned to another version. The wallet
            // never pins one, so no path reaches it today; before NU8 the selector refuses the
            // address instead (see `classify_greedy_proposing`). The version is not reported.
            ProposalError::PqReceiverRequiresV7(_) => Self::no_supported_receivers(context),
            // The amount and the payment's index are the user's own payment, and stay out of the
            // message.
            ProposalError::PqPaymentBelowDustThreshold { .. } => Self::new(
                context,
                ErrorKind::InvalidAmount,
                "the amount is below the smallest a post-quantum output may carry",
            ),
            // The message names the limit and nothing of the transaction: the counts describe the
            // user's own notes and stay out of the report.
            ProposalError::ShieldedActionLimitExceeded(exceeded) => Self::new(
                context,
                ErrorKind::ShieldedActionLimitExceeded,
                match exceeded.limit() {
                    ShieldedLimit::OrchardActions => {
                        "the transaction exceeds the Orchard action limit of ZIP 218; split the payment into several smaller transactions"
                    }
                    ShieldedLimit::IronwoodActions => {
                        "the transaction exceeds the Ironwood action limit of ZIP 218; split the payment into several smaller transactions"
                    }
                    ShieldedLimit::SaplingSpendsAndOutputs => {
                        "the transaction exceeds the Sapling spend and output limit of ZIP 218; split the payment into several smaller transactions"
                    }
                    ShieldedLimit::SproutJoinSplits => {
                        "the transaction exceeds the Sprout JoinSplit limit of ZIP 218; split the payment into several smaller transactions"
                    }
                    ShieldedLimit::GlobalShieldedBudget => {
                        "the transaction exceeds the global shielded budget of ZIP 218; split the payment into several smaller transactions"
                    }
                },
            ),
            _ => Self::new(
                context,
                ErrorKind::ProposalInvalid,
                "the transaction proposal was rejected as invalid",
            ),
        }
    }

    /// Classifies a failure from quoting or proposing the move to Quantum Safe.
    ///
    /// The refusals the move adds to `zcash_client_backend`'s proposal errors each have an
    /// [`ErrorKind`] of their own, and a shortfall is [`ErrorKind::InsufficientFunds`] with its
    /// amounts. Anything else is classified as [`Self::classify_greedy_proposing`] classifies it.
    /// No message carries an amount.
    pub fn classify_quantum_safe_move<DbE, CtE, FeeE, ChE, NoteRef>(
        context: &'static str,
        e: &WalletError<DbE, CtE, GreedyInputSelectorError, FeeE, ChE, NoteRef>,
    ) -> Self {
        let (kind, message) = match e {
            WalletError::Proposal(ProposalError::PqTransferNoReceiver) => (
                ErrorKind::PqTransferNoReceiver,
                "the account's post-quantum receiver is not set up; set it up from the account's seed first",
            ),
            WalletError::Proposal(ProposalError::PqTransferNoIronwoodReceiver) => (
                ErrorKind::PqTransferNoIronwoodReceiver,
                "the move leaves change and the account has no Ironwood receiver to return it to",
            ),
            WalletError::Proposal(ProposalError::PqPaymentBelowDustThreshold { .. }) => (
                ErrorKind::PqPaymentBelowDustThreshold,
                "the amount to move, after the fee, is below the smallest a post-quantum output may carry",
            ),
            WalletError::Proposal(ProposalError::PqTransferInsufficientSource { .. }) => (
                ErrorKind::PqTransferInsufficientSource,
                "a source of the move cannot give the requested value, or holds notes that are not spendable yet",
            ),
            WalletError::Proposal(ProposalError::PqTransferExactLegacyUnsupported) => (
                ErrorKind::PqTransferExactLegacyUnsupported,
                "legacy transparent funds can only be moved in full, not in an exact amount",
            ),
            WalletError::Proposal(ProposalError::ShieldingIncomplete { .. }) => (
                ErrorKind::ShieldingIncomplete,
                "the move would leave legacy transparent funds behind",
            ),
            WalletError::Proposal(ProposalError::IncompatibleTxVersion(_)) => (
                ErrorKind::IncompatibleTxVersion,
                "the move needs a network upgrade that is not active yet",
            ),
            other => return Self::classify_greedy_proposing(context, other),
        };
        Self::new(context, kind, message)
    }

    /// An [`ErrorKind::NoSupportedReceivers`] classification, however upstream reported it.
    fn no_supported_receivers(context: &'static str) -> Self {
        Self::new(
            context,
            ErrorKind::NoSupportedReceivers,
            NO_SUPPORTED_RECEIVERS_MESSAGE,
        )
    }

    /// Classifies a refusal to construct a payment from `error`: a memo for a recipient that can
    /// be paid only through a transparent output is [`ErrorKind::TransparentMemo`], a zero amount
    /// for one is [`ErrorKind::InvalidAmount`], and anything else is
    /// [`ErrorKind::InvalidPaymentRequest`] with `otherwise` as its message.
    ///
    /// A post-quantum-only unified address is such a recipient. No message carries the recipient,
    /// an amount or a payment's index.
    pub fn from_payment_error(
        context: &'static str,
        error: &PaymentError,
        otherwise: &'static str,
    ) -> Self {
        match error {
            PaymentError::TransparentMemo => Self::transparent_memo(context),
            PaymentError::ZeroValuedTransparentOutput => Self::zero_transparent_output(context),
            _ => Self::new(context, ErrorKind::InvalidPaymentRequest, otherwise),
        }
    }

    /// Classifies a refusal of a payment request, as [`Self::from_payment_error`] classifies a
    /// refusal of one payment. The index of the payment the refusal names is not reported.
    pub fn from_zip321_error(
        context: &'static str,
        error: &Zip321Error,
        otherwise: &'static str,
    ) -> Self {
        match error {
            Zip321Error::TransparentMemo(_) => Self::transparent_memo(context),
            Zip321Error::ZeroValuedTransparentOutput(_) => Self::zero_transparent_output(context),
            _ => Self::new(context, ErrorKind::InvalidPaymentRequest, otherwise),
        }
    }

    /// An [`ErrorKind::InvalidAmount`] classification for a zero amount paid to a transparent
    /// output.
    fn zero_transparent_output(context: &'static str) -> Self {
        Self::new(
            context,
            ErrorKind::InvalidAmount,
            ZERO_TRANSPARENT_OUTPUT_MESSAGE,
        )
    }

    /// An [`ErrorKind::TransparentMemo`] classification, however upstream reported it.
    fn transparent_memo(context: &'static str) -> Self {
        Self::new(
            context,
            ErrorKind::TransparentMemo,
            "the recipient cannot receive a memo",
        )
    }

    /// The condition this failure was classified as, for callers that branch on it.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The redacted message: a constant owned by this module, carrying no amount, address, note
    /// identifier or txid, and safe to include in a report submitted off the device.
    pub fn message(&self) -> &'static str {
        self.message
    }

    /// The spendable balance and the amount required, present only when [`Self::kind`] is
    /// [`ErrorKind::InsufficientFunds`] and `None` for every other condition.
    ///
    /// These are deliberately NOT redacted: they exist for the wallet to render to the user
    /// whose own balance they describe. They never enter [`Self::message`], so redacting the
    /// message and reporting these are not in tension.
    pub fn amounts(&self) -> Option<Shortfall> {
        self.amounts
    }

    /// Classifies a failure from proposing a payment (`propose_transfer`, a payment URI, or the
    /// user's send-max), where the wallet explains the send-max categories to the user.
    ///
    /// On top of [`Self::classify`], it reports a transaction too large to propose as
    /// [`ErrorKind::TransactionTooLarge`], a memo for a recipient that cannot receive one as
    /// [`ErrorKind::TransparentMemo`], a zero payment to a recipient paid only through a
    /// transparent output as [`ErrorKind::InvalidAmount`], and a shortfall found during change selection as
    /// [`ErrorKind::InsufficientFunds`] with its amounts. Building a proposal's transactions and
    /// the turnstile use [`Self::classify`] alone, so they report as they always have. The
    /// immediate migration lane adds only the oversized sweep to it; see
    /// [`crate::propose_migration_sweep`].
    pub fn classify_proposing<DbE, CtE, SelE, FeeE, ChE, NoteRef>(
        context: &'static str,
        e: &WalletError<DbE, CtE, SelE, FeeE, ChE, NoteRef>,
    ) -> Self {
        match e {
            // `ChangeError` has its own `InsufficientFunds` variant, which upstream does NOT lift
            // into `Error::InsufficientFunds`, so a shortfall found during change selection is
            // lifted here, with its amounts, into the same kind.
            WalletError::Change(ChangeError::InsufficientFunds {
                available,
                required,
            }) => Self::insufficient_funds(context, *available, *required),
            WalletError::Proposal(e) => Self::classify_proposal(context, e),
            WalletError::Payment(e) => Self::from_payment_error(
                context,
                e,
                "the payment could not be constructed from this request",
            ),
            other => Self::classify(context, other),
        }
    }

    /// Classifies a failure from proposing a payment with the wallet's input selector,
    /// `GreedyInputSelector`, which every payment the wallet proposes uses: a transfer, a payment
    /// URI and the user's send-max.
    ///
    /// On top of [`Self::classify_proposing`], it reports a recipient the selector finds no
    /// receiver to pay as [`ErrorKind::NoSupportedReceivers`], as when upstream reports it itself.
    /// Before NU8 that includes a unified address whose only receiver is post-quantum. The message
    /// carries neither the address nor its receivers.
    pub fn classify_greedy_proposing<DbE, CtE, FeeE, ChE, NoteRef>(
        context: &'static str,
        e: &WalletError<DbE, CtE, GreedyInputSelectorError, FeeE, ChE, NoteRef>,
    ) -> Self {
        match e {
            WalletError::NoteSelection(
                GreedyInputSelectorError::UnsupportedAddress(_)
                | GreedyInputSelectorError::UnsupportedTexAddress,
            ) => Self::no_supported_receivers(context),
            other => Self::classify_proposing(context, other),
        }
    }

    /// Classifies a wallet error from proposal construction or transaction creation.
    ///
    /// `context` names the FFI entry point the failure came from, as described on
    /// [`Self::new`].
    ///
    /// Total by construction: `WalletError` is `#[non_exhaustive]`, and a variant added upstream
    /// falls to the catch-all as [`ErrorKind::Unclassified`] rather than failing to compile or,
    /// worse, leaking through a `Display` fallback.
    pub fn classify<DbE, CtE, SelE, FeeE, ChE, NoteRef>(
        context: &'static str,
        e: &WalletError<DbE, CtE, SelE, FeeE, ChE, NoteRef>,
    ) -> Self {
        let (kind, message) = match e {
            WalletError::DataSource(_) => (
                ErrorKind::DataSourceFailed,
                "the wallet database returned an error",
            ),
            WalletError::CommitmentTree(_) => (
                ErrorKind::CommitmentTreeFailed,
                "the note commitment tree returned an error",
            ),
            // Upstream lifts the two interesting selector failures out before this point
            // (`InputSelectorError::SyncRequired` becomes `ScanRequired` and its
            // `InsufficientFunds` becomes ours), so what is left is the selector's own error and
            // there is nothing more specific to say without rendering it. Proposing with the
            // wallet's selector recognises its unpayable recipient; see
            // [`Self::classify_greedy_proposing`].
            WalletError::NoteSelection(_) => {
                (ErrorKind::NoteSelectionFailed, "input selection failed")
            }
            // Reachable as a second insufficient-funds path: `ChangeError` has its own
            // `InsufficientFunds` variant, which upstream does NOT lift into
            // `Error::InsufficientFunds`, so a shortfall found during change selection arrives
            // here rather than as the classified amount-carrying kind. Proposing lifts it; see
            // [`Self::classify_proposing`].
            WalletError::Change(_) => (
                ErrorKind::ChangeSelectionFailed,
                "change selection failed, possibly for lack of spendable funds",
            ),
            // The wallet has not scanned to a height it can anchor the proposal on. It is the one
            // proposal failure the wallet treats as "scan further, then retry" rather than as a bad
            // request, so it gets its own kind instead of disappearing into `ProposalInvalid` —
            // the wallet used to recognise it by its upstream text, which redaction removes.
            WalletError::Proposal(ProposalError::AnchorNotFound(_)) => (
                ErrorKind::AnchorNotFound,
                "the wallet has not scanned far enough to anchor this payment; retry once scanning catches up",
            ),
            // Upstream checks the ZIP 218 limits when it proposes a transaction and again when it
            // builds a transaction or a PCZT, so the refusal is the same kind here as when
            // proposing.
            WalletError::Proposal(e @ ProposalError::ShieldedActionLimitExceeded(_)) => {
                return Self::classify_proposal(context, e);
            }
            WalletError::Proposal(_) => (
                ErrorKind::ProposalInvalid,
                "the transaction proposal was rejected as invalid",
            ),
            WalletError::ProposalNotSupported => (
                ErrorKind::ProposalNotSupported,
                "the proposal requires a feature this build does not support",
            ),
            WalletError::AccountIdNotRecognized => (
                ErrorKind::AccountNotFound,
                "no account matches the supplied identifier",
            ),
            WalletError::KeyNotRecognized => (
                ErrorKind::AccountNotFound,
                "no account matches the supplied spending key",
            ),
            WalletError::AccountCannotSpend => (
                ErrorKind::AccountCannotSpend,
                "this account cannot spend, so it cannot maintain an accurate balance",
            ),
            WalletError::BalanceError(_) => (
                ErrorKind::BalanceOverflow,
                "an amount computation overflowed or underflowed",
            ),
            WalletError::InsufficientFunds {
                available,
                required,
            } => return Self::insufficient_funds(context, *available, *required),
            WalletError::ScanRequired => (
                ErrorKind::ScanRequired,
                "the wallet must finish scanning before this payment can be prepared",
            ),
            WalletError::Builder(_) => (
                ErrorKind::BuilderFailed,
                "the transaction builder returned an error",
            ),
            WalletError::Payment(_) => (
                ErrorKind::InvalidPaymentRequest,
                "the payment could not be constructed from this request",
            ),
            WalletError::UnsupportedChangeType(_) => (
                ErrorKind::ProposalNotSupported,
                "change was directed to a pool this build does not support",
            ),
            WalletError::NoSupportedReceivers(_) => (
                ErrorKind::NoSupportedReceivers,
                NO_SUPPORTED_RECEIVERS_MESSAGE,
            ),
            // A PCZT cannot carry a post-quantum output yet.
            WalletError::Pczt(PcztError::PqReceiverNotSupported) => (
                ErrorKind::NoSupportedReceivers,
                NO_SUPPORTED_RECEIVERS_MESSAGE,
            ),
            WalletError::KeyNotAvailable(_) => (
                ErrorKind::KeyNotAvailable,
                "a key required to spend one of the selected inputs is not available",
            ),
            WalletError::NoteMismatch(_) => (
                ErrorKind::NoteMismatch,
                "a note selected for spending does not belong to this account",
            ),
            WalletError::Address(_) => (
                ErrorKind::InvalidRecipient,
                "the recipient address in the payment request could not be parsed",
            ),
            WalletError::ExpiryHeightBelowTargetHeight { .. } => (
                ErrorKind::ExpiryHeightInvalid,
                "the requested expiry height is below the proposal's minimum target height",
            ),
            WalletError::ExpiryHeightConflictsWithCanonicalCrossing { .. } => (
                ErrorKind::ExpiryHeightInvalid,
                "the requested expiry height conflicts with the canonical ZIP 318 crossing",
            ),
            // The proposal spends a post-quantum coin, and the call that creates it was given no
            // seed. The wallet asks for the seed and creates the transaction again.
            WalletError::PqSignerNotConfigured => (
                ErrorKind::QuantumSafeSeedRequired,
                "the transaction spends post-quantum funds, which only the wallet's seed can sign",
            ),
            // Variants behind upstream feature gates (`AddressNotRecognized`, the rest of `Pczt`,
            // which is `#[non_exhaustive]`) and any variant added by a future release land here.
            // A dependency bump can widen the enum without silently widening what this module is
            // willing to print.
            _ => (
                ErrorKind::Unclassified,
                "an unclassified wallet error occurred",
            ),
        };

        Self::new(context, kind, message)
    }
}

impl fmt::Display for ClassifiedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.message)
    }
}

impl std::error::Error for ClassifiedError {}

/// The classification of the most recent error, for callers that need to branch on the
/// condition instead of showing a string.
///
/// This value owns heap allocations; see the safety documentation below for how to release it.
///
/// # Safety
///
/// - The value must be freed by passing it to [`zcashlc_free_error_report`], which releases the
///   whole value together with every allocation it owns. Do not free any field on its own, and
///   do not release the value by any other means.
/// - Every field is valid to read until the value is freed, and none may be read afterwards.
/// - `message` is non-null and points to a null-terminated UTF-8 string.
#[repr(C)]
pub struct ErrorReport {
    /// An [`ErrorKind`] discriminant.
    pub kind: u32,
    /// The redacted message: it carries no amount, address, note identifier or txid, so it is
    /// safe to include in an error report submitted off the device.
    pub message: *mut c_char,
    /// The spendable balance in zatoshis, or `-1` when `kind` is not
    /// [`ErrorKind::InsufficientFunds`].
    ///
    /// This is NOT redacted, because it is for the wallet to render to the user whose own
    /// balance it describes.
    pub available: i64,
    /// The amount required in zatoshis, fee included, or `-1` when `kind` is not
    /// [`ErrorKind::InsufficientFunds`]. Not redacted, for the same reason as `available`.
    pub required: i64,
}

/// The sentinel for "this report carries no amount", chosen so a caller that forgets to check
/// `kind` cannot mistake an absent amount for a zero balance.
const NO_AMOUNT: i64 = -1;

/// Takes the most recent error and returns its classification, clearing it in the process
/// exactly as [`zcashlc_clear_last_error`](crate::zcashlc_clear_last_error) would.
///
/// Returns null when there is no error to report. An error that did not come from a classified
/// call site is reported as [`ErrorKind::Unclassified`] with a generic message, and its real
/// text is logged at `debug!` so it stays on the device.
///
/// The returned pointer must be freed with [`zcashlc_free_error_report`].
#[unsafe(no_mangle)]
pub extern "C" fn zcashlc_take_last_error_report() -> *mut ErrorReport {
    let Some(err) = ffi_helpers::error_handling::take_last_error() else {
        return std::ptr::null_mut();
    };

    let report = match err.downcast_ref::<ClassifiedError>() {
        Some(classified) => {
            let (available, required) =
                classified
                    .amounts()
                    .map_or((NO_AMOUNT, NO_AMOUNT), |shortfall| {
                        (
                            u64::from(shortfall.available) as i64,
                            u64::from(shortfall.required) as i64,
                        )
                    });

            ErrorReport {
                kind: classified.kind() as u32,
                message: message_ptr(classified.message()),
                available,
                required,
            }
        }
        None => {
            debug!("unclassified error crossing the FFI boundary: {err:#}");

            ErrorReport {
                kind: ErrorKind::Unclassified as u32,
                message: message_ptr("an unclassified error occurred"),
                available: NO_AMOUNT,
                required: NO_AMOUNT,
            }
        }
    };

    Box::into_raw(Box::new(report))
}

/// Frees an [`ErrorReport`] value.
///
/// # Safety
///
/// - `ptr` must be non-null and must point to a struct having the layout of [`ErrorReport`] as
///   returned by [`zcashlc_take_last_error_report`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zcashlc_free_error_report(ptr: *mut ErrorReport) {
    if !ptr.is_null() {
        let report = unsafe { Box::from_raw(ptr) };
        unsafe { crate::zcashlc_string_free(report.message) };
        drop(report);
    }
}

/// Every message this module produces is a constant it owns, so the only way `CString::new` can
/// fail is an interior nul someone wrote into this file.
fn message_ptr(message: &'static str) -> *mut c_char {
    CString::new(message)
        .unwrap_or_else(|_| c"an unclassified error occurred".to_owned())
        .into_raw()
}

#[cfg(test)]
pub(crate) mod tests;
