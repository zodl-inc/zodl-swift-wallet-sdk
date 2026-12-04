//! Authority checks around cached delegation stages; protocol validation stays in zcash_voting.

use std::sync::Arc;

use zcash_voting::{
    DelegationDriver, DelegationPipeline, DelegationProgressReporter, DelegationSigner, Network,
    PirFleet, VotingError, VotingHotkeyTarget,
    delegate::{DelegationProofStatus, SignedDelegationBundle},
    observability::ObservationScope,
    round::VotingDb,
};

use super::wallet_access::AuthorizedVotingWalletOpener;

pub(super) struct AuthorizedDelegationDriver {
    pub(super) pipeline: Arc<DelegationPipeline<AuthorizedVotingWalletOpener>>,
    pub(super) authority: AuthorizedVotingWalletOpener,
}

impl DelegationDriver for AuthorizedDelegationDriver {
    fn round_id(&self) -> &str {
        self.pipeline.round_id()
    }

    fn network(&self) -> Network {
        self.pipeline.network()
    }

    fn delegation_target(&self) -> Option<VotingHotkeyTarget> {
        self.pipeline.delegation_target()
    }

    fn wallet_id(&self) -> &str {
        self.pipeline.wallet_id()
    }

    fn shares_database_with(&self, database: &VotingDb) -> bool {
        self.pipeline.shares_database_with(database)
    }

    fn prepare_blocking(
        &self,
        bundle: u32,
        pir: &PirFleet,
        progress: &dyn DelegationProgressReporter,
    ) -> Result<DelegationProofStatus, VotingError> {
        self.authority.require_authority()?;
        self.pipeline.prepare_blocking(bundle, pir, progress)
    }

    fn prepare_blocking_observed(
        &self,
        bundle: u32,
        pir: &PirFleet,
        progress: &dyn DelegationProgressReporter,
        observations: &ObservationScope,
    ) -> Result<DelegationProofStatus, VotingError> {
        self.authority.require_authority()?;
        self.pipeline
            .prepare_blocking_observed(bundle, pir, progress, observations)
    }

    fn prove_and_sign_blocking(
        &self,
        bundle: u32,
        signer: &DelegationSigner,
        pir: &PirFleet,
        progress: &dyn DelegationProgressReporter,
    ) -> Result<SignedDelegationBundle, VotingError> {
        self.authority.require_authority()?;
        self.pipeline
            .prove_and_sign_blocking(bundle, signer, pir, progress)
    }

    fn prove_and_sign_blocking_observed(
        &self,
        bundle: u32,
        signer: &DelegationSigner,
        pir: &PirFleet,
        progress: &dyn DelegationProgressReporter,
        observations: &ObservationScope,
    ) -> Result<SignedDelegationBundle, VotingError> {
        self.authority.require_authority()?;
        self.pipeline
            .prove_and_sign_blocking_observed(bundle, signer, pir, progress, observations)
    }

    fn resign_blocking(
        &self,
        bundle: u32,
        signer: &DelegationSigner,
    ) -> Result<[u8; 64], VotingError> {
        self.authority.require_authority()?;
        self.pipeline.resign_blocking(bundle, signer)
    }

    fn resign_blocking_observed(
        &self,
        bundle: u32,
        signer: &DelegationSigner,
        observations: &ObservationScope,
    ) -> Result<[u8; 64], VotingError> {
        self.authority.require_authority()?;
        self.pipeline
            .resign_blocking_observed(bundle, signer, observations)
    }
}
