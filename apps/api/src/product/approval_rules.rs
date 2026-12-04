//! Operator inspection and revocation of shared runtime approval rules.
use super::ProductWorkspaceId;
use crate::{ApiError, ApiErrorResponse, ApiState, docs};
use axum::{
    Json,
    extract::{Path, State},
};
use rove_app_bootstrap::approval_rules::ApprovalRuleStore;
use rove_foundation::approval_rules::ApprovalRule;

async fn store(state: &ApiState, id: &ProductWorkspaceId) -> Result<ApprovalRuleStore, ApiError> {
    let workspace = state.product_store()?.get_workspace(id).await?;
    let mut config = state.inner.config.clone();
    config.rebase_to_workspace(&workspace.canonical_root);
    ApprovalRuleStore::for_config(&config)
        .map_err(|_| ApiError::internal("approval rule policy unavailable"))?
        .ok_or_else(|| ApiError::conflict("operator approval rule storage unavailable"))
}

#[utoipa::path(get, path = "/product/workspaces/{workspace_id}/approval-rules", tag = docs::PRODUCT_TAG,
security(("BearerAuth" = [])), params(("workspace_id" = ProductWorkspaceId, Path)),
responses((status = 200, body = Vec<ApprovalRule>), (status = 404, body = ApiErrorResponse), (status = 409, body = ApiErrorResponse)))]
pub(crate) async fn list(
    State(state): State<ApiState>,
    Path(id): Path<ProductWorkspaceId>,
) -> Result<Json<Vec<ApprovalRule>>, ApiError> {
    let rules = store(&state, &id)
        .await?
        .list()
        .map_err(|_| ApiError::conflict("approval rule storage unavailable"))?;
    Ok(Json(rules))
}

#[utoipa::path(delete, path = "/product/workspaces/{workspace_id}/approval-rules/{rule_id}", tag = docs::PRODUCT_TAG,
security(("BearerAuth" = [])), params(("workspace_id" = ProductWorkspaceId, Path), ("rule_id" = String, Path)),
responses((status = 200, body = bool), (status = 404, body = ApiErrorResponse), (status = 409, body = ApiErrorResponse)))]
pub(crate) async fn revoke(
    State(state): State<ApiState>,
    Path((id, rule_id)): Path<(ProductWorkspaceId, String)>,
) -> Result<Json<bool>, ApiError> {
    Ok(Json(store(&state, &id).await?.revoke(&rule_id).map_err(
        |_| ApiError::conflict("approval rule could not be revoked"),
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_app_bootstrap::{AppConfig, UserStateRoots};
    use rove_foundation::approval_rules::{ApprovalRuleChoice, ApprovalRuleScope};
    use rove_foundation::{
        root::Workspace,
        types::{CallId, ToolApprovalRequest},
    };
    use rove_product_store::{CreateProductWorkspaceRequest, ProductWorkspaceKind};

    #[tokio::test]
    async fn endpoints_list_and_revoke_only_the_requested_workspace_rules() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let workspace = Workspace::detect(&root).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&root);
        config.user_state_roots = Some(UserStateRoots::from_root(temp.path().join("operator")));
        let rules = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
        let state = ApiState::new(workspace, config).unwrap();
        let project = state
            .product_store()
            .unwrap()
            .create_workspace(CreateProductWorkspaceRequest {
                root,
                kind: ProductWorkspaceKind::Folder,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let id = rules
            .grant(
                &ToolApprovalRequest {
                    session_id: None,
                    rule_grant: None,
                    call_id: CallId::new(),
                    name: "write_file".into(),
                    args: serde_json::json!({}),
                    reason: "test".into(),
                },
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                },
            )
            .unwrap();
        let listed = list(State(state.clone()), Path(project.id.clone()))
            .await
            .unwrap()
            .0;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert!(listed[0].active);
        let other_root = temp.path().join("other-workspace");
        std::fs::create_dir(&other_root).unwrap();
        let other = state
            .product_store()
            .unwrap()
            .create_workspace(CreateProductWorkspaceRequest {
                root: other_root,
                kind: ProductWorkspaceKind::Folder,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        assert!(
            list(State(state.clone()), Path(other.id.clone()))
                .await
                .unwrap()
                .0
                .is_empty()
        );
        assert!(
            !revoke(State(state.clone()), Path((other.id, id.clone())))
                .await
                .unwrap()
                .0
        );

        assert!(
            revoke(State(state.clone()), Path((project.id.clone(), id.clone())))
                .await
                .unwrap()
                .0
        );
        assert!(
            !revoke(State(state.clone()), Path((project.id.clone(), id)))
                .await
                .unwrap()
                .0
        );
        assert!(
            list(State(state.clone()), Path(project.id))
                .await
                .unwrap()
                .0
                .is_empty()
        );
        let missing = ProductWorkspaceId::new();
        assert!(list(State(state.clone()), Path(missing)).await.is_err());
        state.shutdown().await;
    }
}
