//! The network-upgrade gate for the pool migration: what the migration may do in the run-up to a
//! network upgrade that changes the consensus branch (NU7, NU8 and any later upgrade the network
//! gives an activation height), and which transactions may still be submitted once the chain is
//! there.
//!
//! A transaction commits to the consensus branch it was built for, and a block accepts only
//! transactions of the branch its own height is under. The migration builds and signs a whole run
//! ahead of time and sends it over many blocks, so a run that straddles a gated activation would
//! be left holding signed transactions that no block can include, and the notes they spend would
//! stay reserved for them. The gate keeps a run between two activations:
//!
//! - [`gate_phase`] says whether new scheduled work may start at the next height. Below the last
//!   gated activation, the scheduled lane is paused until the next one
//!   ([`GatePhase::PausedUntil`]); the immediate lane stays open, and valid committed work may
//!   still be proved and submitted. From the last gated activation on, on a network with no gated
//!   upgrade, and for an internal host using the bypass, the gate is [`GatePhase::Open`].
//! - [`check_submittable`] is the check every submission passes, migration or not, whatever the
//!   phase: the transaction must be built for the branch the next block is under, and it must not
//!   have expired by then.
//! - [`upgrade_verdict`] decides, once the chain has reached a gated activation, whether a run that
//!   was under way when the branch changed is over, because a transaction of it that is not mined
//!   was built for the old branch and so never can be.
//!
//! The gated upgrades are the entries of [`UPGRADES_IN_ORDER`] from NU7 on that the network gives
//! an activation height. The `Parameters` contract keeps those heights from decreasing along that
//! list, so they need no sorting.
//!
//! Everything here is a pure function of the network parameters and the heights it is given. The
//! callers decide which height to ask about, and nothing here reads a wallet or a server.

use pczt::Pczt;
use zcash_pool_migration::engine::MigrationTxState;
use zcash_protocol::consensus::{
    BlockHeight, BranchId, NetworkUpgrade, Parameters, UPGRADES_IN_ORDER,
};

/// What the migration may do at a given next height, as [`gate_phase`] decides it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GatePhase {
    /// No gate applies: the network has no gated upgrade, every gated upgrade is active at the
    /// next height, or the host opted out.
    Open,
    /// The next height is below a gated activation: new scheduled work is paused until that
    /// upgrade, while the immediate lane and valid committed work remain available.
    PausedUntil { activation: BlockHeight },
}

/// The activation heights of the gated upgrades the network has, lowest first.
fn gated_activations<P: Parameters>(params: &P) -> impl Iterator<Item = BlockHeight> + '_ {
    let first = UPGRADES_IN_ORDER
        .iter()
        .position(|upgrade| *upgrade == NetworkUpgrade::Nu7)
        .unwrap_or(UPGRADES_IN_ORDER.len());
    UPGRADES_IN_ORDER[first..]
        .iter()
        .filter_map(|upgrade| params.activation_height(*upgrade))
}

/// The lowest gated activation height, or `None` when the network has no gated upgrade.
pub(crate) fn first_gated_activation<P: Parameters>(params: &P) -> Option<BlockHeight> {
    gated_activations(params).next()
}

/// The lowest gated activation height strictly above `height`.
pub(crate) fn next_gated_activation<P: Parameters>(
    params: &P,
    height: BlockHeight,
) -> Option<BlockHeight> {
    gated_activations(params).find(|activation| *activation > height)
}

/// The highest gated activation height at or below `height`.
pub(crate) fn last_gated_activation<P: Parameters>(
    params: &P,
    height: BlockHeight,
) -> Option<BlockHeight> {
    gated_activations(params)
        .filter(|activation| *activation <= height)
        .last()
}

/// The gated activation height to report as the network's, given the wallet's next height when
/// the gate had to read it: the upcoming one, else the last one. With no next height (the gate was
/// not judged, so no tip was read) it is the first gated activation. `None` when the network has
/// no gated upgrade.
pub(crate) fn availability_activation<P: Parameters>(
    params: &P,
    next_height: Option<BlockHeight>,
) -> Option<BlockHeight> {
    match next_height {
        None => first_gated_activation(params),
        Some(height) => {
            next_gated_activation(params, height).or_else(|| last_gated_activation(params, height))
        }
    }
}

/// The phase of the gate at `next_height`, the height of the next block to be mined: the wallet's
/// chain tip plus one. It is [`GatePhase::PausedUntil`] the lowest gated activation above
/// `next_height`, and [`GatePhase::Open`] when there is none. With `bypass` the gate is
/// [`GatePhase::Open`] at every height.
pub(crate) fn gate_phase<P: Parameters>(
    params: &P,
    next_height: BlockHeight,
    bypass: bool,
) -> GatePhase {
    if bypass {
        return GatePhase::Open;
    }
    match next_gated_activation(params, next_height) {
        Some(activation) => GatePhase::PausedUntil { activation },
        None => GatePhase::Open,
    }
}

/// Why a transaction may not be submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmissionRefusal {
    /// The transaction is built for another consensus branch than the next block is under.
    WrongBranch,
    /// The transaction has expired by the next height.
    Expired,
}

impl SubmissionRefusal {
    /// The stable text the refusal is reported under. Callers outside this crate match on it, so
    /// it must not change.
    pub(crate) fn code(self) -> &'static str {
        match self {
            SubmissionRefusal::WrongBranch => "wrong_branch",
            SubmissionRefusal::Expired => "expired",
        }
    }
}

/// Whether a transaction may be submitted when the next block to be mined has height
/// `next_height`.
///
/// `branch_id` is the consensus branch ID the transaction's encoding carries, or `None` when the
/// encoding commits to no branch (before v5), in which case only the expiry is checked. The branch
/// is checked first, so a transaction that is wrong on both counts is refused as
/// [`SubmissionRefusal::WrongBranch`]. An `expiry_height` of 0 means the transaction does not
/// expire; otherwise it has expired when `expiry_height < next_height`, since it can still be
/// mined in the block at its expiry height.
pub(crate) fn check_submittable<P: Parameters>(
    params: &P,
    branch_id: Option<u32>,
    expiry_height: BlockHeight,
    next_height: BlockHeight,
) -> Result<(), SubmissionRefusal> {
    let next_branch = u32::from(BranchId::for_height(params, next_height));
    if branch_id.is_some_and(|branch_id| branch_id != next_branch) {
        return Err(SubmissionRefusal::WrongBranch);
    }
    if u32::from(expiry_height) != 0 && expiry_height < next_height {
        return Err(SubmissionRefusal::Expired);
    }
    Ok(())
}

/// The consensus branch ID a PCZT is built for, or `None` when `pczt` does not parse as one.
pub(crate) fn pczt_consensus_branch_id(pczt: &[u8]) -> Option<u32> {
    Pczt::parse(pczt)
        .ok()
        .map(|parsed| *parsed.global().consensus_branch_id())
}

/// Whether a migration run that was under way when a gated upgrade activated is over, as
/// [`upgrade_verdict`] decides it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpgradeVerdict {
    /// No transaction of the run is stranded by an upgrade.
    Clear,
    /// The run is over: a transaction that is not mined was built for the old branch, so it never
    /// can be. `activation` is the height of the upgrade that stranded it, the last gated
    /// activation at or below the next height.
    Interrupted { activation: BlockHeight },
    /// Every transaction that was built for the old branch and is not mined may already have been
    /// sent, so the wallet has to scan up to the block before the stranding upgrade's activation
    /// before it can tell whether the run is over.
    AwaitScan,
}

/// Whether the migration run whose transactions are `rows` is over, given that the next block to
/// be mined is at `next_height` and the wallet has scanned every block up to `fully_scanned`. Each
/// row is a transaction's lifecycle state and the bytes of its PCZT.
///
/// The judging upgrade is the last gated activation at or below `next_height`. The answer is
/// [`UpgradeVerdict::Clear`] on a network with no gated upgrade and before the first activation. A
/// row that slept through two upgrades is judged against the later one, which is the cautious wait.
/// From that activation on, a row is stale when it is unmined, its PCZT parses, and the branch it
/// is built for is not the one the next block is under. A row whose PCZT does not parse has no
/// readable branch, so it is skipped. No stale row leaves the run
/// [`Clear`](UpgradeVerdict::Clear), and a stale row that was never sent (`AwaitingSignature` or
/// `Signed`) ends it at once. A stale `Proved` or `Broadcast` row may already have been sent, and
/// mined before the activation without the wallet's scan having seen the block yet, so it ends the
/// run only once the scan has reached the block before the activation: until then the answer is
/// [`UpgradeVerdict::AwaitScan`].
pub(crate) fn upgrade_verdict<'a, P: Parameters>(
    params: &P,
    rows: impl IntoIterator<Item = (MigrationTxState, &'a [u8])>,
    next_height: BlockHeight,
    fully_scanned: Option<BlockHeight>,
) -> UpgradeVerdict {
    let Some(activation) = last_gated_activation(params, next_height) else {
        return UpgradeVerdict::Clear;
    };
    let next_branch = u32::from(BranchId::for_height(params, next_height));
    let mut awaiting_scan = false;
    for (state, pczt) in rows {
        let may_have_been_sent = match state {
            MigrationTxState::AwaitingSignature | MigrationTxState::Signed => false,
            MigrationTxState::Proved | MigrationTxState::Broadcast { .. } => true,
            // A mined transaction is settled, whichever branch it was built for.
            MigrationTxState::Mined { .. } => continue,
        };
        let Some(branch) = pczt_consensus_branch_id(pczt) else {
            continue;
        };
        if branch == next_branch {
            continue;
        }
        if !may_have_been_sent {
            return UpgradeVerdict::Interrupted { activation };
        }
        awaiting_scan = true;
    }
    if !awaiting_scan {
        UpgradeVerdict::Clear
    } else if fully_scanned.is_some_and(|scanned| scanned >= activation - 1) {
        UpgradeVerdict::Interrupted { activation }
    } else {
        UpgradeVerdict::AwaitScan
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pczt::roles::creator::Creator;
    use zcash_protocol::TxId;
    use zcash_protocol::consensus::{MAIN_NETWORK, TEST_NETWORK};
    use zcash_protocol::local_consensus::LocalNetwork;

    const MAINNET_NU7: u32 = 3_543_405;
    const MAINNET_NU8: u32 = 3_685_000;
    const TESTNET_NU7: u32 = 4_465_026;
    const TESTNET_NU8: u32 = 4_726_000;

    fn h(height: u32) -> BlockHeight {
        BlockHeight::from_u32(height)
    }

    /// Every upgrade before NU7 at height 1, and NU7 where given. `None` is a network on which NU7
    /// never activates.
    fn custom(nu7: Option<u32>) -> LocalNetwork {
        custom_with(nu7, None)
    }

    /// As [`custom`], with NU8 where given.
    fn custom_with(nu7: Option<u32>, nu8: Option<u32>) -> LocalNetwork {
        let one = Some(h(1));
        LocalNetwork {
            overwinter: one,
            sapling: one,
            blossom: one,
            heartwood: one,
            canopy: one,
            nu5: one,
            nu6: one,
            nu6_1: one,
            nu6_2: one,
            nu6_3: one,
            nu7: nu7.map(h),
            nu8: nu8.map(h),
        }
    }

    /// The branch ID as a transaction's encoding carries it.
    fn encoded(branch: BranchId) -> Option<u32> {
        Some(u32::from(branch))
    }

    /// The encoding of an empty PCZT built for `branch`.
    fn pczt_for(branch: BranchId) -> Vec<u8> {
        Creator::new(u32::from(branch), 3_600_000, 133, None, None)
            .expect("a PCZT can be created for every branch from NU5 on")
            .build()
            .expect("an empty PCZT builds")
            .serialize()
            .expect("an empty PCZT serializes")
    }

    fn broadcast() -> MigrationTxState {
        MigrationTxState::Broadcast {
            txid: TxId::from_bytes([1u8; 32]),
        }
    }

    fn mined() -> MigrationTxState {
        MigrationTxState::Mined {
            txid: TxId::from_bytes([2u8; 32]),
            height: h(3_543_000),
        }
    }

    /// The verdict on mainnet for `rows` at the next height `next`, with the wallet fully scanned
    /// up to `scanned`.
    fn mainnet_verdict(
        rows: &[(MigrationTxState, &[u8])],
        next: u32,
        scanned: Option<u32>,
    ) -> UpgradeVerdict {
        upgrade_verdict(&MAIN_NETWORK, rows.iter().copied(), h(next), scanned.map(h))
    }

    // ----- gate_phase -----

    #[test]
    fn gate_phase_pauses_scheduled_work_until_mainnet_activation() {
        for next in [3_543_356, 3_543_357, 3_543_404] {
            assert_eq!(
                gate_phase(&MAIN_NETWORK, h(next), false),
                GatePhase::PausedUntil {
                    activation: h(MAINNET_NU7)
                },
                "next height {next}"
            );
        }
    }

    /// Mainnet activates NU8 at 3,685,000, so from NU7 on new scheduled work stays paused until
    /// NU8, as it is before NU7, and the gate opens only at NU8.
    #[test]
    fn gate_phase_pauses_mainnet_scheduled_work_from_nu7_until_nu8() {
        for next in [MAINNET_NU7, 3_600_000, MAINNET_NU8 - 1] {
            assert_eq!(
                gate_phase(&MAIN_NETWORK, h(next), false),
                GatePhase::PausedUntil {
                    activation: h(MAINNET_NU8)
                },
                "next height {next}"
            );
        }
        for next in [MAINNET_NU8, 3_700_000] {
            assert_eq!(
                gate_phase(&MAIN_NETWORK, h(next), false),
                GatePhase::Open,
                "next height {next}"
            );
        }
    }

    #[test]
    fn gate_phase_is_open_with_the_bypass() {
        // Both earlier and immediately before activation, the bypass opens scheduled work.
        for next in [3_543_000, 3_543_400] {
            assert_eq!(
                gate_phase(&MAIN_NETWORK, h(next), true),
                GatePhase::Open,
                "next height {next}"
            );
        }
    }

    #[test]
    fn gate_phase_pauses_scheduled_work_until_testnet_activation() {
        assert_eq!(
            gate_phase(&TEST_NETWORK, h(TESTNET_NU7), false),
            GatePhase::PausedUntil {
                activation: h(TESTNET_NU8)
            }
        );
        assert_eq!(
            gate_phase(&TEST_NETWORK, h(4_000_000), false),
            GatePhase::PausedUntil {
                activation: h(TESTNET_NU7)
            }
        );
        // New scheduled work stays paused through the final preactivation block.
        assert_eq!(
            gate_phase(&TEST_NETWORK, h(4_464_977), false),
            GatePhase::PausedUntil {
                activation: h(TESTNET_NU7)
            }
        );
        for next in [4_464_978, 4_465_025] {
            assert_eq!(
                gate_phase(&TEST_NETWORK, h(next), false),
                GatePhase::PausedUntil {
                    activation: h(TESTNET_NU7)
                },
                "next height {next}"
            );
        }
    }

    #[test]
    fn gate_phase_is_open_on_a_network_without_nu7() {
        // Mainnet's NU7 height is no fallback for a network that has none.
        for next in [3_543_000, 3_543_400, 3_543_405, 3_600_000] {
            assert_eq!(
                gate_phase(&custom(None), h(next), false),
                GatePhase::Open,
                "next height {next}"
            );
        }
    }

    #[test]
    fn gate_phase_handles_an_activation_near_genesis() {
        // Even an activation near genesis pauses new scheduled work at every earlier height.
        let early = custom(Some(10));
        for next in [0, 9] {
            assert_eq!(
                gate_phase(&early, h(next), false),
                GatePhase::PausedUntil { activation: h(10) },
                "next height {next}"
            );
        }
        assert_eq!(gate_phase(&early, h(10), false), GatePhase::Open);
        // An activation at 49 has the same policy at genesis and the following block.
        let network = custom(Some(49));
        assert_eq!(
            gate_phase(&network, h(0), false),
            GatePhase::PausedUntil { activation: h(49) }
        );
        assert_eq!(
            gate_phase(&network, h(1), false),
            GatePhase::PausedUntil { activation: h(49) }
        );
    }

    // ----- gated upgrades -----

    #[test]
    fn gated_activations_follow_the_upgrade_order_from_nu7() {
        assert_eq!(first_gated_activation(&MAIN_NETWORK), Some(h(MAINNET_NU7)));
        assert_eq!(first_gated_activation(&TEST_NETWORK), Some(h(TESTNET_NU7)));
        assert_eq!(first_gated_activation(&custom(None)), None);
        for (height, next, last) in [
            (4_465_025, Some(TESTNET_NU7), None),
            (4_465_026, Some(TESTNET_NU8), Some(TESTNET_NU7)),
            (4_725_999, Some(TESTNET_NU8), Some(TESTNET_NU7)),
            (4_726_000, None, Some(TESTNET_NU8)),
            (5_000_000, None, Some(TESTNET_NU8)),
        ] {
            assert_eq!(
                next_gated_activation(&TEST_NETWORK, h(height)),
                next.map(h),
                "next above {height}"
            );
            assert_eq!(
                last_gated_activation(&TEST_NETWORK, h(height)),
                last.map(h),
                "last at or below {height}"
            );
        }
        // Mainnet's NU8 at 3,685,000 is its next gated activation from NU7 on.
        assert_eq!(
            next_gated_activation(&MAIN_NETWORK, h(3_600_000)),
            Some(h(MAINNET_NU8))
        );
        assert_eq!(
            last_gated_activation(&MAIN_NETWORK, h(3_600_000)),
            Some(h(MAINNET_NU7))
        );
        assert_eq!(next_gated_activation(&MAIN_NETWORK, h(MAINNET_NU8)), None);
        assert_eq!(
            last_gated_activation(&MAIN_NETWORK, h(MAINNET_NU8)),
            Some(h(MAINNET_NU8))
        );
    }

    #[test]
    fn gate_phase_pauses_until_testnet_nu8_between_nu7_and_nu8() {
        assert_eq!(
            gate_phase(&TEST_NETWORK, h(4_465_025), false),
            GatePhase::PausedUntil {
                activation: h(TESTNET_NU7)
            }
        );
        for next in [4_465_026, 4_600_000, 4_725_999] {
            assert_eq!(
                gate_phase(&TEST_NETWORK, h(next), false),
                GatePhase::PausedUntil {
                    activation: h(TESTNET_NU8)
                },
                "next height {next}"
            );
            assert_eq!(
                gate_phase(&TEST_NETWORK, h(next), true),
                GatePhase::Open,
                "bypass at {next}"
            );
        }
        for next in [4_726_000, 4_800_000] {
            assert_eq!(
                gate_phase(&TEST_NETWORK, h(next), false),
                GatePhase::Open,
                "next height {next}"
            );
        }
    }

    #[test]
    fn gate_phase_with_nu7_and_nu8_at_one_height_pauses_until_it() {
        let shared = custom_with(Some(1_000), Some(1_000));
        assert_eq!(
            gate_phase(&shared, h(999), false),
            GatePhase::PausedUntil {
                activation: h(1_000)
            }
        );
        assert_eq!(gate_phase(&shared, h(1_000), false), GatePhase::Open);
    }

    #[test]
    fn availability_activation_names_the_upcoming_gated_upgrade_else_the_last() {
        assert_eq!(
            availability_activation(&TEST_NETWORK, None),
            Some(h(TESTNET_NU7))
        );
        assert_eq!(
            availability_activation(&TEST_NETWORK, Some(h(4_000_000))),
            Some(h(TESTNET_NU7))
        );
        assert_eq!(
            availability_activation(&TEST_NETWORK, Some(h(4_465_026))),
            Some(h(TESTNET_NU8))
        );
        assert_eq!(
            availability_activation(&TEST_NETWORK, Some(h(4_726_000))),
            Some(h(TESTNET_NU8))
        );
        // Between mainnet's NU7 and NU8, the upcoming gated upgrade is NU8.
        assert_eq!(
            availability_activation(&MAIN_NETWORK, Some(h(3_600_000))),
            Some(h(MAINNET_NU8))
        );
        assert_eq!(
            availability_activation(&MAIN_NETWORK, Some(h(MAINNET_NU8))),
            Some(h(MAINNET_NU8))
        );
        assert_eq!(
            availability_activation(&MAIN_NETWORK, None),
            Some(h(MAINNET_NU7))
        );
        assert_eq!(availability_activation(&custom(None), Some(h(10))), None);
    }

    /// The verdict on testnet for `rows` at the next height `next`, with the wallet fully scanned
    /// up to `scanned`.
    fn testnet_verdict(
        rows: &[(MigrationTxState, &[u8])],
        next: u32,
        scanned: Option<u32>,
    ) -> UpgradeVerdict {
        upgrade_verdict(&TEST_NETWORK, rows.iter().copied(), h(next), scanned.map(h))
    }

    #[test]
    fn upgrade_verdict_judges_testnet_rows_against_nu8() {
        let nu7 = pczt_for(BranchId::Nu7);
        let nu8 = pczt_for(BranchId::Nu8);
        // Built for NU7: current between NU7 and NU8, stranded from NU8.
        assert_eq!(
            testnet_verdict(&[(MigrationTxState::Signed, &nu7)], 4_725_999, None),
            UpgradeVerdict::Clear
        );
        assert_eq!(
            testnet_verdict(&[(MigrationTxState::Signed, &nu7)], 4_726_000, None),
            UpgradeVerdict::Interrupted {
                activation: h(TESTNET_NU8)
            }
        );
        // Possibly sent: waits for the scan to reach the block before NU8, not before NU7.
        assert_eq!(
            testnet_verdict(&[(broadcast(), &nu7)], 4_726_000, Some(4_725_998)),
            UpgradeVerdict::AwaitScan
        );
        assert_eq!(
            testnet_verdict(&[(broadcast(), &nu7)], 4_726_000, None),
            UpgradeVerdict::AwaitScan
        );
        assert_eq!(
            testnet_verdict(&[(broadcast(), &nu7)], 4_726_000, Some(4_725_999)),
            UpgradeVerdict::Interrupted {
                activation: h(TESTNET_NU8)
            }
        );
        // Built for NU8 from NU8 on: current.
        assert_eq!(
            testnet_verdict(&[(MigrationTxState::Signed, &nu8)], 4_726_000, None),
            UpgradeVerdict::Clear
        );
        // Between NU7 and NU8, an NU6.3 row is judged against NU7, as on mainnet.
        let nu6_3 = pczt_for(BranchId::Nu6_3);
        assert_eq!(
            testnet_verdict(&[(MigrationTxState::Signed, &nu6_3)], 4_500_000, None),
            UpgradeVerdict::Interrupted {
                activation: h(TESTNET_NU7)
            }
        );
    }

    #[test]
    fn upgrade_verdict_judges_a_row_that_slept_through_both_upgrades_against_nu8() {
        let nu6_3 = pczt_for(BranchId::Nu6_3);
        let at = |state, scanned: Option<u32>| {
            testnet_verdict(&[(state, nu6_3.as_slice())], 4_800_000, scanned)
        };
        assert_eq!(
            at(MigrationTxState::Signed, None),
            UpgradeVerdict::Interrupted {
                activation: h(TESTNET_NU8)
            }
        );
        assert_eq!(at(broadcast(), Some(4_725_998)), UpgradeVerdict::AwaitScan);
        assert_eq!(
            at(broadcast(), Some(4_725_999)),
            UpgradeVerdict::Interrupted {
                activation: h(TESTNET_NU8)
            }
        );
    }

    // ----- check_submittable -----

    #[test]
    fn check_submittable_accepts_the_next_heights_branch_unexpired() {
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu6_3),
                h(3_594_240),
                h(3_543_404)
            ),
            Ok(())
        );
    }

    #[test]
    fn check_submittable_refuses_a_branch_other_than_the_next_heights() {
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu6_3),
                h(3_600_000),
                h(3_543_405)
            ),
            Err(SubmissionRefusal::WrongBranch)
        );
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu7),
                h(3_600_000),
                h(3_543_404)
            ),
            Err(SubmissionRefusal::WrongBranch)
        );
        // An ID that is no known branch is just as wrong.
        assert_eq!(
            check_submittable(&MAIN_NETWORK, Some(0xdead_beef), h(3_600_000), h(3_543_404)),
            Err(SubmissionRefusal::WrongBranch)
        );
        // The branch is checked before the expiry: this transaction is wrong on both counts.
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu6_3),
                h(3_543_000),
                h(3_543_405)
            ),
            Err(SubmissionRefusal::WrongBranch)
        );
    }

    #[test]
    fn check_submittable_refuses_a_transaction_expired_at_the_next_height() {
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu7),
                h(3_600_000),
                h(3_600_001)
            ),
            Err(SubmissionRefusal::Expired)
        );
        // It can still be mined in the block at its expiry height.
        assert_eq!(
            check_submittable(
                &MAIN_NETWORK,
                encoded(BranchId::Nu7),
                h(3_600_000),
                h(3_600_000)
            ),
            Ok(())
        );
    }

    /// The block at 9,000,000 is under NU8, which mainnet activates at 3,685,000, so the
    /// transaction is built for NU8 there.
    #[test]
    fn check_submittable_treats_expiry_zero_as_none() {
        assert_eq!(
            check_submittable(&MAIN_NETWORK, encoded(BranchId::Nu8), h(0), h(9_000_000)),
            Ok(())
        );
    }

    #[test]
    fn check_submittable_skips_the_branch_when_the_encoding_has_none() {
        assert_eq!(
            check_submittable(&MAIN_NETWORK, None, h(3_600_000), h(3_700_000)),
            Err(SubmissionRefusal::Expired)
        );
        assert_eq!(
            check_submittable(&MAIN_NETWORK, None, h(3_600_000), h(3_543_405)),
            Ok(())
        );
    }

    #[test]
    fn submission_refusals_are_reported_under_their_stable_codes() {
        assert_eq!(SubmissionRefusal::WrongBranch.code(), "wrong_branch");
        assert_eq!(SubmissionRefusal::Expired.code(), "expired");
    }

    // ----- pczt_consensus_branch_id -----

    #[test]
    fn pczt_consensus_branch_id_reads_the_global_branch() {
        assert_eq!(
            pczt_consensus_branch_id(&pczt_for(BranchId::Nu7)),
            Some(0x7719_0ad9)
        );
        assert_eq!(
            pczt_consensus_branch_id(&pczt_for(BranchId::Nu6_3)),
            encoded(BranchId::Nu6_3)
        );
        assert_eq!(pczt_consensus_branch_id(&[0u8]), None);
    }

    // ----- upgrade_verdict -----

    #[test]
    fn upgrade_verdict_is_clear_before_activation() {
        let old = pczt_for(BranchId::Nu6_3);
        assert_eq!(
            mainnet_verdict(
                &[(MigrationTxState::Signed, old.as_slice())],
                3_543_404,
                None
            ),
            UpgradeVerdict::Clear
        );
        // Nothing is judged before the activation, whatever branch a row is built for: this one
        // is built for NU7, which the block at 3,543,404 is not yet under.
        let ahead = pczt_for(BranchId::Nu7);
        assert_eq!(
            mainnet_verdict(
                &[(MigrationTxState::Signed, ahead.as_slice())],
                3_543_404,
                None
            ),
            UpgradeVerdict::Clear
        );
    }

    #[test]
    fn upgrade_verdict_interrupts_signed_and_awaiting_signature_rows_of_the_old_branch() {
        let old = pczt_for(BranchId::Nu6_3);
        for state in [
            MigrationTxState::Signed,
            MigrationTxState::AwaitingSignature,
        ] {
            assert_eq!(
                mainnet_verdict(&[(state, old.as_slice())], 3_543_405, None),
                UpgradeVerdict::Interrupted {
                    activation: h(MAINNET_NU7)
                },
                "{state:?}"
            );
        }

        // Such a row ends the run at once, even beside a row that is still waiting for the scan.
        let unsent = (MigrationTxState::Signed, old.as_slice());
        let sent = (broadcast(), old.as_slice());
        assert_eq!(
            mainnet_verdict(&[sent, unsent], 3_543_405, Some(3_000_000)),
            UpgradeVerdict::Interrupted {
                activation: h(MAINNET_NU7)
            }
        );
        assert_eq!(
            mainnet_verdict(&[unsent, sent], 3_543_405, Some(3_000_000)),
            UpgradeVerdict::Interrupted {
                activation: h(MAINNET_NU7)
            }
        );
    }

    #[test]
    fn upgrade_verdict_awaits_the_scan_for_proved_and_broadcast_rows() {
        let old = pczt_for(BranchId::Nu6_3);
        let proved = (MigrationTxState::Proved, old.as_slice());
        let sent = (broadcast(), old.as_slice());
        for rows in [vec![proved], vec![sent], vec![proved, sent]] {
            // The row may have been mined before the activation without the scan having seen it,
            // until the scan has passed the block before the activation.
            assert_eq!(
                mainnet_verdict(&rows, 3_543_405, Some(3_543_403)),
                UpgradeVerdict::AwaitScan
            );
            assert_eq!(
                mainnet_verdict(&rows, 3_543_405, Some(3_543_404)),
                UpgradeVerdict::Interrupted {
                    activation: h(MAINNET_NU7)
                }
            );
            assert_eq!(
                mainnet_verdict(&rows, 3_543_405, Some(3_600_000)),
                UpgradeVerdict::Interrupted {
                    activation: h(MAINNET_NU7)
                }
            );
            assert_eq!(
                mainnet_verdict(&rows, 3_543_405, None),
                UpgradeVerdict::AwaitScan
            );
        }
    }

    #[test]
    fn upgrade_verdict_ignores_mined_current_branch_and_unparseable_rows() {
        let old = pczt_for(BranchId::Nu6_3);
        let current = pczt_for(BranchId::Nu7);
        assert_eq!(
            mainnet_verdict(
                &[
                    (mined(), old.as_slice()),
                    (MigrationTxState::Signed, current.as_slice()),
                    (MigrationTxState::Signed, &[0u8]),
                ],
                3_543_405,
                None
            ),
            UpgradeVerdict::Clear
        );
    }

    #[test]
    fn upgrade_verdict_is_clear_on_a_network_without_nu7() {
        // A row for another branch than the network's current one, which an upgrade would strand.
        let old = pczt_for(BranchId::Nu6_2);
        let rows = [(MigrationTxState::Signed, old.as_slice())];
        assert_eq!(
            upgrade_verdict(&custom(None), rows, h(3_543_405), None),
            UpgradeVerdict::Clear
        );
        // The same row, on a network that does upgrade, is stranded.
        assert_eq!(
            upgrade_verdict(&custom(Some(1)), rows, h(3_543_405), None),
            UpgradeVerdict::Interrupted { activation: h(1) }
        );
    }
}
