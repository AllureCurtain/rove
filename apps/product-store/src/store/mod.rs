//! SQLite ProductStore implementation lane.
//!
//! Product metadata is API-global and intentionally contains no canonical
//! runtime event payloads. Every async trait operation crosses a blocking
//! boundary before opening SQLite.

mod attachments;
mod repository;
mod schedule;
mod schema;
mod search;
mod validation;

pub(crate) use repository::insert_delivery_retry_session;
pub use search::bounded_snippet;
pub use validation::canonical_workspace_key;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    ClaimedTaskFire, CommitProductRunBinding, CreateProductControlRequest,
    CreateProductForkRequest, CreateProductMessageAnnotationRequest, CreateProductMessageRequest,
    CreateProductProviderProfileRequest, CreateProductReviewRecord, CreateProductSessionRequest,
    CreateProductWorkspaceRequest, CreateScheduledTaskRequest, CreateStagedAttachmentRequest,
    M1BrowserMigrationPreflight, M1BrowserMigrationRequest, M1BrowserMigrationResponse,
    PreparedM1BrowserMigration, ProductAttachmentId, ProductAttachmentRecord,
    ProductAttachmentStatus, ProductControl, ProductControlId, ProductControlKind,
    ProductControlStatus, ProductErrorCode, ProductEventPage, ProductFollowupTurnClaim,
    ProductFork, ProductMessage, ProductMessageAnnotation, ProductMessageAnnotationId,
    ProductMessageDelivery, ProductMessagePage, ProductMessagePageQuery, ProductMessageSearchPage,
    ProductMessageSearchQuery, ProductMessageSearchScope, ProductPreferences,
    ProductProviderProfile, ProductProviderProfileId, ProductResumeHealth, ProductReview,
    ProductReviewFindingsQuery, ProductReviewFindingsResponse, ProductReviewId,
    ProductScheduledTask, ProductScheduledTaskId, ProductSearchPage, ProductSearchQuery,
    ProductSession, ProductSessionContext, ProductSessionId, ProductSessionModelConfig,
    ProductSessionOutcome, ProductSessionPage, ProductSessionPageQuery, ProductSessionRecovery,
    ProductSessionRunBinding, ProductSessionRunModelView, ProductSessionStatus, ProductStore,
    ProductStoreError, ProductTaskRun, ProductTaskRunId, ProductTurnClaim, ProductTurnClaimId,
    ProductTurnControlFinish, ProductWorkspace, ProductWorkspaceId, RecoverProductSessionOwnership,
    TaskFireResolution, UpdateProductMessageAnnotationRequest, UpdateProductPreferencesRequest,
    UpdateProductProviderProfileRequest, UpdateProductSessionModelConfigRequest,
    UpdateProductSessionRequest, UpdateScheduledTaskRequest, VerifiedProductForkBoundary,
};
use rove_foundation::types::RunId;

use repository::ProductRepository;
use schema::ProductDatabase;

#[derive(Debug, Clone)]
struct SqliteProductStore {
    repository: ProductRepository,
    lifetime_guard: Option<Arc<dyn std::fmt::Debug + Send + Sync>>,
}

impl SqliteProductStore {
    /// Open the API-global product database synchronously.
    ///
    /// API state is also constructed outside a Tokio runtime in some callers,
    /// so schema migration and conservative stale-claim recovery happen here.
    fn open(path: impl Into<PathBuf>, busy_timeout_ms: u64) -> Result<Self, ProductStoreError> {
        let repository =
            ProductRepository::new(ProductDatabase::new(path.into(), busy_timeout_ms)?);
        repository.initialize_and_recover()?;
        Ok(Self {
            repository,
            lifetime_guard: None,
        })
    }

    async fn blocking<T, F>(&self, operation: F) -> Result<T, ProductStoreError>
    where
        T: Send + 'static,
        F: FnOnce(ProductRepository) -> Result<T, ProductStoreError> + Send + 'static,
    {
        let repository = self.repository.clone();
        let guard = self.lifetime_guard.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            operation(repository)
        })
        .await
        .map_err(|_| {
            ProductStoreError::new(
                ProductErrorCode::ProductStorageFailure,
                "product store blocking operation did not complete",
            )
        })?
    }
}

/// Construct the API-global product store for coordinator-owned state wiring.
pub fn open_product_store(
    path: PathBuf,
    busy_timeout_ms: u64,
) -> Result<Arc<dyn ProductStore>, ProductStoreError> {
    Ok(Arc::new(SqliteProductStore::open(path, busy_timeout_ms)?))
}

/// Keep a host resource alive through database workers even when their async
/// callers time out or are cancelled.
pub fn open_product_store_with_guard(
    path: PathBuf,
    busy_timeout_ms: u64,
    guard: Arc<dyn std::fmt::Debug + Send + Sync>,
) -> Result<Arc<dyn ProductStore>, ProductStoreError> {
    let mut store = SqliteProductStore::open(path, busy_timeout_ms)?;
    store.lifetime_guard = Some(guard);
    Ok(Arc::new(store))
}

#[async_trait]
impl ProductStore for SqliteProductStore {
    async fn recover_stale_turn_claims(&self) -> Result<u64, ProductStoreError> {
        self.blocking(|repository| repository.recover_stale_turn_claims())
            .await
    }

    async fn list_workspaces(&self) -> Result<Vec<ProductWorkspace>, ProductStoreError> {
        self.blocking(|repository| repository.list_workspaces())
            .await
    }

    async fn list_delivery_workspace_bindings(
        &self,
    ) -> Result<Vec<crate::DeliveryWorkspaceBinding>, ProductStoreError> {
        self.blocking(|repository| repository.list_delivery_workspace_bindings())
            .await
    }

    async fn create_isolated_session(
        &self,
        request: crate::NewIsolatedSession,
    ) -> Result<crate::DeliveryWorktree, ProductStoreError> {
        self.blocking(move |repository| repository.create_isolated_session(request))
            .await
    }

    async fn get_workspace(
        &self,
        workspace_id: &ProductWorkspaceId,
    ) -> Result<ProductWorkspace, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        self.blocking(move |repository| repository.get_workspace(&workspace_id))
            .await
    }

    async fn create_workspace(
        &self,
        request: CreateProductWorkspaceRequest,
    ) -> Result<ProductWorkspace, ProductStoreError> {
        self.blocking(move |repository| repository.create_workspace(request))
            .await
    }

    async fn delete_workspace(
        &self,
        workspace_id: &ProductWorkspaceId,
    ) -> Result<(), ProductStoreError> {
        let workspace_id = workspace_id.clone();
        self.blocking(move |repository| repository.delete_workspace(&workspace_id))
            .await
    }

    async fn list_sessions(
        &self,
        query: ProductSessionPageQuery,
    ) -> Result<ProductSessionPage, ProductStoreError> {
        self.blocking(move |repository| repository.list_sessions(&query))
            .await
    }

    async fn create_session(
        &self,
        request: CreateProductSessionRequest,
    ) -> Result<ProductSession, ProductStoreError> {
        self.blocking(move |repository| repository.create_session(request))
            .await
    }

    async fn update_session(
        &self,
        session_id: &ProductSessionId,
        request: UpdateProductSessionRequest,
    ) -> Result<ProductSession, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.update_session(&session_id, request))
            .await
    }

    async fn delete_session(&self, session_id: &ProductSessionId) -> Result<(), ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.delete_session(&session_id))
            .await
    }

    async fn get_session_tags(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<String>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.get_session_tags(&session_id))
            .await
    }

    async fn set_session_tags(
        &self,
        session_id: &ProductSessionId,
        tags: Vec<String>,
    ) -> Result<Vec<String>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.set_session_tags(&session_id, tags))
            .await
    }

    async fn get_session_model_config(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<ProductSessionModelConfig, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.get_session_model_config(&session_id))
            .await
    }

    async fn update_session_model_config(
        &self,
        session_id: &ProductSessionId,
        request: UpdateProductSessionModelConfigRequest,
    ) -> Result<ProductSessionModelConfig, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| {
            repository.update_session_model_config(&session_id, request)
        })
        .await
    }

    async fn list_session_run_models(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductSessionRunModelView>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_session_run_models(&session_id))
            .await
    }

    async fn get_session_context(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<ProductSessionContext, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.get_session_context(&session_id))
            .await
    }

    async fn list_run_bindings(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductSessionRunBinding>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_run_bindings(&session_id))
            .await
    }

    async fn create_review(
        &self,
        record: CreateProductReviewRecord,
    ) -> Result<(ProductReview, bool), ProductStoreError> {
        self.blocking(move |repository| repository.create_review(record))
            .await
    }

    async fn list_reviews(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductReview>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_reviews(&session_id))
            .await
    }

    async fn get_review(
        &self,
        review_id: &ProductReviewId,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.get_review(&review_id))
            .await
    }

    async fn bind_review_runtime(
        &self,
        review_id: &ProductReviewId,
        runtime_session_id: rove_foundation::types::SessionId,
        job_id: rove_foundation::types::JobId,
        run_id: rove_foundation::types::RunId,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| {
            repository.bind_review_runtime(&review_id, runtime_session_id, job_id, run_id)
        })
        .await
    }

    async fn finalize_review(
        &self,
        review_id: &ProductReviewId,
        result: rove_review::ReviewResult,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.finalize_review(&review_id, result))
            .await
    }

    async fn cancel_review(
        &self,
        review_id: &ProductReviewId,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.cancel_review(&review_id))
            .await
    }

    async fn mark_review_needs_attention(
        &self,
        review_id: &ProductReviewId,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.mark_review_needs_attention(&review_id))
            .await
    }

    async fn mark_review_unavailable(
        &self,
        review_id: &ProductReviewId,
    ) -> Result<ProductReview, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.mark_review_unavailable(&review_id))
            .await
    }

    async fn list_review_findings(
        &self,
        review_id: &ProductReviewId,
        query: ProductReviewFindingsQuery,
    ) -> Result<ProductReviewFindingsResponse, ProductStoreError> {
        let review_id = review_id.clone();
        self.blocking(move |repository| repository.list_review_findings(&review_id, query))
            .await
    }

    async fn create_fork(
        &self,
        request: CreateProductForkRequest,
        boundary: VerifiedProductForkBoundary,
    ) -> Result<(ProductSession, ProductFork, bool), ProductStoreError> {
        self.blocking(move |repository| repository.create_fork(request, boundary))
            .await
    }

    async fn replay_fork(
        &self,
        parent_session_id: &ProductSessionId,
        request: &CreateProductForkRequest,
    ) -> Result<Option<(ProductSession, ProductFork)>, ProductStoreError> {
        let parent_session_id = parent_session_id.clone();
        let request = request.clone();
        self.blocking(move |repository| repository.replay_fork(&parent_session_id, &request))
            .await
    }

    async fn list_forks(
        &self,
        parent_session_id: &ProductSessionId,
    ) -> Result<Vec<ProductFork>, ProductStoreError> {
        let parent_session_id = parent_session_id.clone();
        self.blocking(move |repository| repository.list_forks(&parent_session_id))
            .await
    }

    async fn claim_session_turn(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<ProductTurnClaim, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.claim_session_turn(&session_id))
            .await
    }

    async fn commit_run_binding(
        &self,
        binding: CommitProductRunBinding,
    ) -> Result<ProductSessionRunBinding, ProductStoreError> {
        self.blocking(move |repository| repository.commit_run_binding(binding))
            .await
    }

    async fn recover_session_ownership(
        &self,
        ownership: RecoverProductSessionOwnership,
    ) -> Result<ProductSessionRecovery, ProductStoreError> {
        self.blocking(move |repository| repository.recover_session_ownership(&ownership))
            .await
    }

    async fn finish_session_turn(
        &self,
        claim_id: &ProductTurnClaimId,
        status: ProductSessionStatus,
    ) -> Result<(), ProductStoreError> {
        let claim_id = claim_id.clone();
        self.blocking(move |repository| repository.finish_session_turn(&claim_id, status))
            .await
    }

    async fn finish_session_turn_and_claim_followup(
        &self,
        claim_id: &ProductTurnClaimId,
    ) -> Result<Option<ProductFollowupTurnClaim>, ProductStoreError> {
        let claim_id = claim_id.clone();
        self.blocking(move |repository| {
            repository.finish_session_turn_and_claim_followup(&claim_id)
        })
        .await
    }

    async fn drop_unapplied_steers_for_turn(
        &self,
        claim_id: &ProductTurnClaimId,
        run_id: RunId,
        reason: &str,
    ) -> Result<Vec<ProductControl>, ProductStoreError> {
        let claim_id = claim_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| {
            repository.drop_unapplied_steers_for_turn(&claim_id, run_id, &reason)
        })
        .await
    }

    async fn finish_session_turn_and_abandon_pending_controls(
        &self,
        claim_id: &ProductTurnClaimId,
        run_id: Option<RunId>,
        status: ProductSessionStatus,
        outcome: Option<ProductSessionOutcome>,
        reason: &str,
    ) -> Result<ProductTurnControlFinish, ProductStoreError> {
        let claim_id = claim_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| {
            repository.finish_session_turn_and_abandon_pending_controls(
                &claim_id, run_id, status, outcome, &reason,
            )
        })
        .await
    }

    async fn list_provider_profiles(
        &self,
    ) -> Result<Vec<ProductProviderProfile>, ProductStoreError> {
        self.blocking(|repository| repository.list_provider_profiles())
            .await
    }

    async fn get_provider_profile(
        &self,
        profile_id: &ProductProviderProfileId,
    ) -> Result<ProductProviderProfile, ProductStoreError> {
        let profile_id = profile_id.clone();
        self.blocking(move |repository| repository.get_provider_profile(&profile_id))
            .await
    }

    async fn create_provider_profile(
        &self,
        request: CreateProductProviderProfileRequest,
    ) -> Result<ProductProviderProfile, ProductStoreError> {
        self.blocking(move |repository| repository.create_provider_profile(request))
            .await
    }

    async fn update_provider_profile(
        &self,
        profile_id: &ProductProviderProfileId,
        request: UpdateProductProviderProfileRequest,
    ) -> Result<ProductProviderProfile, ProductStoreError> {
        let profile_id = profile_id.clone();
        self.blocking(move |repository| repository.update_provider_profile(&profile_id, request))
            .await
    }

    async fn delete_provider_profile(
        &self,
        profile_id: &ProductProviderProfileId,
    ) -> Result<(), ProductStoreError> {
        let profile_id = profile_id.clone();
        self.blocking(move |repository| repository.delete_provider_profile(&profile_id))
            .await
    }

    async fn unbind_provider_profile_references(
        &self,
        profile_id: &ProductProviderProfileId,
    ) -> Result<(), ProductStoreError> {
        let profile_id = profile_id.clone();
        self.blocking(move |repository| repository.unbind_provider_profile_references(&profile_id))
            .await
    }

    async fn upsert_provider_catalog_identity(
        &self,
        profile_id: &ProductProviderProfileId,
        label: &str,
        provider_type: crate::ProductProviderType,
        catalog_revision: &str,
    ) -> Result<(), ProductStoreError> {
        let profile_id = profile_id.clone();
        let label = label.to_string();
        let catalog_revision = catalog_revision.to_string();
        self.blocking(move |repository| {
            repository.upsert_provider_catalog_identity(
                &profile_id,
                &label,
                provider_type,
                &catalog_revision,
            )
        })
        .await
    }

    async fn get_preferences(&self) -> Result<ProductPreferences, ProductStoreError> {
        self.blocking(|repository| repository.get_preferences())
            .await
    }

    async fn update_preferences(
        &self,
        request: UpdateProductPreferencesRequest,
    ) -> Result<ProductPreferences, ProductStoreError> {
        self.blocking(move |repository| repository.update_preferences(request))
            .await
    }

    async fn get_resume_health(&self) -> Result<ProductResumeHealth, ProductStoreError> {
        self.blocking(|repository| repository.get_resume_health())
            .await
    }

    async fn preflight_m1_browser_migration(
        &self,
        request: &M1BrowserMigrationRequest,
    ) -> Result<M1BrowserMigrationPreflight, ProductStoreError> {
        let request = request.clone();
        self.blocking(move |repository| repository.preflight_m1_browser_migration(&request))
            .await
    }

    async fn apply_m1_browser_migration(
        &self,
        migration: PreparedM1BrowserMigration,
    ) -> Result<M1BrowserMigrationResponse, ProductStoreError> {
        self.blocking(move |repository| repository.apply_m1_browser_migration(migration))
            .await
    }

    async fn create_control(
        &self,
        session_id: &ProductSessionId,
        kind: ProductControlKind,
        request: CreateProductControlRequest,
    ) -> Result<(ProductControl, bool), ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.create_control(&session_id, kind, request))
            .await
    }

    async fn create_message(
        &self,
        session_id: &ProductSessionId,
        request: CreateProductMessageRequest,
    ) -> Result<(ProductMessage, bool), ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.create_message(&session_id, request))
            .await
    }

    async fn promote_message(
        &self,
        session_id: &ProductSessionId,
        message_id: &ProductControlId,
        delivery: ProductMessageDelivery,
    ) -> Result<ProductMessage, ProductStoreError> {
        let session_id = session_id.clone();
        let message_id = message_id.clone();
        self.blocking(move |repository| {
            repository.promote_message(&session_id, &message_id, delivery)
        })
        .await
    }

    async fn reorder_messages(
        &self,
        session_id: &ProductSessionId,
        ordered_ids: &[ProductControlId],
    ) -> Result<Vec<ProductMessage>, ProductStoreError> {
        let session_id = session_id.clone();
        let ordered_ids = ordered_ids.to_vec();
        self.blocking(move |repository| repository.reorder_messages(&session_id, &ordered_ids))
            .await
    }

    async fn revoke_message(
        &self,
        session_id: &ProductSessionId,
        message_id: &ProductControlId,
    ) -> Result<ProductMessage, ProductStoreError> {
        let session_id = session_id.clone();
        let message_id = message_id.clone();
        self.blocking(move |repository| repository.revoke_message(&session_id, &message_id))
            .await
    }

    async fn list_messages(
        &self,
        session_id: &ProductSessionId,
        query: ProductMessagePageQuery,
    ) -> Result<ProductMessagePage, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_messages(&session_id, query))
            .await
    }

    async fn search_messages(
        &self,
        session_id: &ProductSessionId,
        query: ProductMessageSearchQuery,
    ) -> Result<ProductMessageSearchPage, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.search_messages(&session_id, &query))
            .await
    }

    async fn search_scoped_messages(
        &self,
        scope: &ProductMessageSearchScope,
        query: ProductSearchQuery,
    ) -> Result<ProductSearchPage, ProductStoreError> {
        let scope = scope.clone();
        self.blocking(move |repository| repository.search_scoped_messages(&scope, &query))
            .await
    }

    async fn get_message(
        &self,
        session_id: &ProductSessionId,
        message_id: &ProductControlId,
    ) -> Result<ProductMessage, ProductStoreError> {
        let session_id = session_id.clone();
        let message_id = message_id.clone();
        self.blocking(move |repository| repository.get_message(&session_id, &message_id))
            .await
    }

    async fn find_message_by_seq(
        &self,
        session_id: &ProductSessionId,
        seq: i64,
    ) -> Result<Option<ProductMessage>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.find_message_by_seq(&session_id, seq))
            .await
    }

    async fn list_controls(
        &self,
        session_id: &ProductSessionId,
        filter: Option<ProductControlStatus>,
    ) -> Result<Vec<ProductControl>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_controls(&session_id, filter))
            .await
    }

    async fn get_control(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
    ) -> Result<ProductControl, ProductStoreError> {
        let session_id = session_id.clone();
        let control_id = control_id.clone();
        self.blocking(move |repository| repository.get_control(&session_id, &control_id))
            .await
    }

    async fn transition_control(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
        from: ProductControlStatus,
        to: ProductControlStatus,
        applied_run_id: Option<&RunId>,
    ) -> Result<ProductControl, ProductStoreError> {
        let session_id = session_id.clone();
        let control_id = control_id.clone();
        let applied_run_id = applied_run_id.copied();
        self.blocking(move |repository| {
            repository.transition_control(
                &session_id,
                &control_id,
                from,
                to,
                applied_run_id.as_ref(),
            )
        })
        .await
    }

    async fn confirm_abandoned_followup(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
    ) -> Result<ProductControl, ProductStoreError> {
        let session_id = session_id.clone();
        let control_id = control_id.clone();
        self.blocking(move |repository| {
            repository.confirm_abandoned_followup(&session_id, &control_id)
        })
        .await
    }

    async fn abandon_pending_controls(
        &self,
        session_id: &ProductSessionId,
        reason: &str,
    ) -> Result<u64, ProductStoreError> {
        let session_id = session_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| repository.abandon_pending_controls(&session_id, &reason))
            .await
    }

    async fn list_pending_followups(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductControl>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_pending_followups(&session_id))
            .await
    }

    async fn claim_next_pending_followup(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Option<ProductControl>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.claim_next_pending_followup(&session_id))
            .await
    }

    async fn claim_next_followup_turn(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Option<ProductFollowupTurnClaim>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.claim_next_followup_turn(&session_id))
            .await
    }

    async fn requeue_followup_turn(
        &self,
        claim_id: &ProductTurnClaimId,
        control_id: &ProductControlId,
    ) -> Result<(), ProductStoreError> {
        let claim_id = claim_id.clone();
        let control_id = control_id.clone();
        self.blocking(move |repository| repository.requeue_followup_turn(&claim_id, &control_id))
            .await
    }

    async fn reserve_followup_run(
        &self,
        claim_id: &ProductTurnClaimId,
        control_id: &ProductControlId,
        run_id: RunId,
    ) -> Result<(), ProductStoreError> {
        let claim_id = claim_id.clone();
        let control_id = control_id.clone();
        self.blocking(move |repository| {
            repository.reserve_followup_run(&claim_id, &control_id, run_id)
        })
        .await
    }

    async fn abandon_followup_turn(
        &self,
        claim_id: &ProductTurnClaimId,
        control_id: &ProductControlId,
        reason: &str,
    ) -> Result<(), ProductStoreError> {
        let claim_id = claim_id.clone();
        let control_id = control_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| {
            repository.abandon_followup_turn(&claim_id, &control_id, &reason)
        })
        .await
    }

    async fn list_idle_sessions_with_pending_followups(
        &self,
    ) -> Result<Vec<ProductSessionId>, ProductStoreError> {
        self.blocking(|repository| repository.list_idle_sessions_with_pending_followups())
            .await
    }

    async fn drop_pending_steers(
        &self,
        session_id: &ProductSessionId,
        reason: &str,
    ) -> Result<Vec<ProductControl>, ProductStoreError> {
        let session_id = session_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| repository.drop_pending_steers(&session_id, &reason))
            .await
    }

    async fn abandon_pending_followups(
        &self,
        session_id: &ProductSessionId,
        reason: &str,
    ) -> Result<Vec<ProductControl>, ProductStoreError> {
        let session_id = session_id.clone();
        let reason = reason.to_string();
        self.blocking(move |repository| repository.abandon_pending_followups(&session_id, &reason))
            .await
    }

    async fn list_product_events(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<ProductEventPage, ProductStoreError> {
        self.blocking(move |repository| repository.list_product_events(after, limit))
            .await
    }

    async fn latest_product_event_seq(&self) -> Result<i64, ProductStoreError> {
        self.blocking(|repository| repository.latest_product_event_seq())
            .await
    }

    async fn record_workspace_file_op(
        &self,
        workspace_id: &ProductWorkspaceId,
        summary: String,
    ) -> Result<i64, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        self.blocking(move |repository| repository.record_workspace_file_op(&workspace_id, summary))
            .await
    }

    async fn resolve_attachment_session(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<(), ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.resolve_attachment_session(&session_id))
            .await
    }

    async fn create_staged_attachment(
        &self,
        session_id: &ProductSessionId,
        request: CreateStagedAttachmentRequest,
    ) -> Result<ProductAttachmentRecord, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.create_staged_attachment(&session_id, request))
            .await
    }

    async fn attachment_for_session(
        &self,
        session_id: &ProductSessionId,
        attachment_id: &ProductAttachmentId,
    ) -> Result<Option<ProductAttachmentRecord>, ProductStoreError> {
        let session_id = session_id.clone();
        let attachment_id = attachment_id.clone();
        self.blocking(move |repository| {
            repository.attachment_for_session(&session_id, &attachment_id)
        })
        .await
    }

    async fn expire_staged_attachments(
        &self,
        limit: usize,
    ) -> Result<Vec<ProductAttachmentRecord>, ProductStoreError> {
        self.blocking(move |repository| repository.expire_staged_attachments(limit))
            .await
    }

    async fn attachment_statuses_for_session(
        &self,
        session_id: &ProductSessionId,
        limit: usize,
    ) -> Result<Vec<(ProductAttachmentId, ProductAttachmentStatus)>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| {
            repository.attachment_statuses_for_session(&session_id, limit)
        })
        .await
    }

    async fn create_scheduled_task(
        &self,
        request: CreateScheduledTaskRequest,
    ) -> Result<(ProductScheduledTask, bool), ProductStoreError> {
        self.blocking(move |repository| repository.create_scheduled_task(request))
            .await
    }

    async fn list_scheduled_tasks(&self) -> Result<Vec<ProductScheduledTask>, ProductStoreError> {
        self.blocking(|repository| repository.list_scheduled_tasks())
            .await
    }

    async fn list_scheduled_tasks_for_session(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductScheduledTask>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_scheduled_tasks_for_session(&session_id))
            .await
    }

    async fn get_scheduled_task(
        &self,
        task_id: &ProductScheduledTaskId,
    ) -> Result<ProductScheduledTask, ProductStoreError> {
        let task_id = task_id.clone();
        self.blocking(move |repository| repository.get_scheduled_task(&task_id))
            .await
    }

    async fn update_scheduled_task(
        &self,
        task_id: &ProductScheduledTaskId,
        request: UpdateScheduledTaskRequest,
    ) -> Result<ProductScheduledTask, ProductStoreError> {
        let task_id = task_id.clone();
        self.blocking(move |repository| repository.update_scheduled_task(&task_id, request))
            .await
    }

    async fn delete_scheduled_task(
        &self,
        task_id: &ProductScheduledTaskId,
    ) -> Result<(), ProductStoreError> {
        let task_id = task_id.clone();
        self.blocking(move |repository| repository.delete_scheduled_task(&task_id))
            .await
    }

    async fn list_task_runs(
        &self,
        task_id: &ProductScheduledTaskId,
        limit: usize,
    ) -> Result<Vec<ProductTaskRun>, ProductStoreError> {
        let task_id = task_id.clone();
        self.blocking(move |repository| repository.list_task_runs(&task_id, limit))
            .await
    }

    async fn claim_due_task_fires(
        &self,
        now: &str,
        limit: usize,
    ) -> Result<Vec<ClaimedTaskFire>, ProductStoreError> {
        let now = now.to_string();
        self.blocking(move |repository| repository.claim_due_task_fires(&now, limit))
            .await
    }

    async fn resolve_task_fire(
        &self,
        run_id: &ProductTaskRunId,
        outcome: TaskFireResolution,
    ) -> Result<(), ProductStoreError> {
        let run_id = run_id.clone();
        self.blocking(move |repository| repository.resolve_task_fire(&run_id, outcome))
            .await
    }

    async fn reserve_task_fire(
        &self,
        task_id: &ProductScheduledTaskId,
        fire_at: &str,
    ) -> Result<ProductTaskRunId, ProductStoreError> {
        let task_id = task_id.clone();
        let fire_at = fire_at.to_string();
        self.blocking(move |repository| repository.reserve_task_fire(&task_id, &fire_at))
            .await
    }

    async fn create_message_annotation(
        &self,
        session_id: &ProductSessionId,
        request: CreateProductMessageAnnotationRequest,
    ) -> Result<(ProductMessageAnnotation, bool), ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.create_message_annotation(&session_id, request))
            .await
    }

    async fn list_message_annotations(
        &self,
        session_id: &ProductSessionId,
    ) -> Result<Vec<ProductMessageAnnotation>, ProductStoreError> {
        let session_id = session_id.clone();
        self.blocking(move |repository| repository.list_message_annotations(&session_id))
            .await
    }

    async fn get_message_annotation(
        &self,
        session_id: &ProductSessionId,
        annotation_id: &ProductMessageAnnotationId,
    ) -> Result<ProductMessageAnnotation, ProductStoreError> {
        let session_id = session_id.clone();
        let annotation_id = annotation_id.clone();
        self.blocking(move |repository| {
            repository.get_message_annotation(&session_id, &annotation_id)
        })
        .await
    }

    async fn update_message_annotation(
        &self,
        session_id: &ProductSessionId,
        annotation_id: &ProductMessageAnnotationId,
        request: UpdateProductMessageAnnotationRequest,
    ) -> Result<ProductMessageAnnotation, ProductStoreError> {
        let session_id = session_id.clone();
        let annotation_id = annotation_id.clone();
        self.blocking(move |repository| {
            repository.update_message_annotation(&session_id, &annotation_id, request)
        })
        .await
    }

    async fn delete_message_annotation(
        &self,
        session_id: &ProductSessionId,
        annotation_id: &ProductMessageAnnotationId,
    ) -> Result<(), ProductStoreError> {
        let session_id = session_id.clone();
        let annotation_id = annotation_id.clone();
        self.blocking(move |repository| {
            repository.delete_message_annotation(&session_id, &annotation_id)
        })
        .await
    }
}

#[cfg(test)]
mod pagination_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tests;
