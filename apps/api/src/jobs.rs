//! `/jobs`, `/runs`, and `/providers` HTTP handlers and generic job launch.

use super::*;

const MAX_PLAN_REVIEW_FIELD_BYTES: usize = 4096;
const MAX_PLAN_REVIEW_BYTES: usize = 16 * 1024;
const MAX_PLAN_REVIEW_STEP_ID_BYTES: usize = 128;
const MAX_PLAN_REVIEW_STEP_COMMENTS: usize = 128;

#[utoipa::path(
    post,
    path = "/jobs",
    tag = docs::JOBS_TAG,
    security(("BearerAuth" = [])),
    request_body = CreateJobRequest,
    responses(
        (status = 200, description = "Job created", body = CreateJobResponse, content_type = "application/json"),
        (status = 400, description = "Invalid job request", body = ApiErrorResponse, content_type = "application/json"),
        (status = 409, description = "Resume or product-session conflict", body = ApiErrorResponse, content_type = "application/json"),
        (status = 503, description = "Product store unavailable", body = ApiErrorResponse, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = ApiErrorResponse, content_type = "application/json")
    )
)]
pub(crate) async fn create_job(
    State(state): State<ApiState>,
    body: Result<Json<CreateJobRequest>, JsonRejection>,
) -> Result<Json<CreateJobResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_JOB_BODY_MESSAGE)?;
    if req.message.trim().is_empty() {
        return Err(ApiError::bad_request("message must not be empty"));
    }

    if req.product_session_id.is_some() && req.resume.is_some() {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionResumeConflict.as_str(),
            "product-session jobs resolve resume from the server binding; omit resume",
        ));
    }

    let response = start_tracked_job(state, req)
        .await
        .map_err(|_| ApiError::internal("job start task did not complete"))??;

    Ok(Json(response))
}

pub(crate) fn start_tracked_job(
    state: ApiState,
    req: CreateJobRequest,
) -> oneshot::Receiver<Result<CreateJobResponse, ApiError>> {
    let (response_tx, response_rx) = oneshot::channel();
    let job_starts = state.inner.job_starts.clone();
    drop(job_starts.spawn(async move {
        let result = prepare_and_start_job(state, req).await;
        let _ = response_tx.send(result);
    }));
    response_rx
}

pub(crate) async fn prepare_and_start_job(
    state: ApiState,
    req: CreateJobRequest,
) -> Result<CreateJobResponse, ApiError> {
    let launch = prepare_job_launch(&state, &req).await?;
    let record = Arc::clone(&launch.record);
    let response = CreateJobResponse {
        job_id: record.job_id,
        run_id: record.run_id,
        resumed_from_run_id: record.resumed_from_run_id,
        workspace_activation: record.config.project_activation_state().into(),
    };
    start_job_supervisor(state, launch).await;

    Ok(response)
}

#[utoipa::path(
    post,
    path = "/providers/models",
    tag = docs::PROVIDERS_TAG,
    security(("BearerAuth" = [])),
    request_body = ProviderModelsRequest,
    responses(
        (status = 200, description = "Provider model catalog", body = ProviderModelsResponse, content_type = "application/json"),
        (status = 400, description = "Invalid provider profile or missing key env", body = serde_json::Value, content_type = "application/json"),
        (status = 429, description = "Provider rate limited the inventory request", body = ApiErrorResponse, content_type = "application/json"),
        (status = 504, description = "Provider inventory request timed out", body = ApiErrorResponse, content_type = "application/json"),
        (status = 502, description = "Provider model inventory request failed", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn list_provider_models(
    State(_state): State<ApiState>,
    body: Result<Json<ProviderModelsRequest>, JsonRejection>,
) -> Result<Json<ProviderModelsResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_PROVIDER_BODY_MESSAGE)?;
    let profile = normalize_provider_profile(&req.provider)?;
    let key_env = provider_key_env(&profile);
    let inventory = provider_inventory(&profile, &key_env, req.models_endpoint.as_deref()).await?;
    Ok(Json(ProviderModelsResponse {
        provider: profile.name,
        provider_type: profile.provider_type,
        wire_protocol: profile.wire_protocol,
        api_base: profile.api_base,
        key_env,
        key_present: inventory.key_present,
        models_count: inventory.models.len(),
        models: inventory.models,
    }))
}

#[utoipa::path(
    post,
    path = "/providers/test",
    tag = docs::PROVIDERS_TAG,
    security(("BearerAuth" = [])),
    request_body = ProviderTestRequest,
    responses(
        (status = 200, description = "Provider inventory check result", body = ProviderTestResponse, content_type = "application/json"),
        (status = 400, description = "Invalid provider profile", body = serde_json::Value, content_type = "application/json"),
        (status = 429, description = "Provider rate limited the inventory request", body = ApiErrorResponse, content_type = "application/json"),
        (status = 504, description = "Provider inventory request timed out", body = ApiErrorResponse, content_type = "application/json"),
        (status = 502, description = "Provider inventory request failed", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn test_provider(
    State(_state): State<ApiState>,
    body: Result<Json<ProviderTestRequest>, JsonRejection>,
) -> Result<Json<ProviderTestResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_PROVIDER_BODY_MESSAGE)?;
    let profile = normalize_provider_profile(&req.provider)?;
    let key_env = provider_key_env(&profile);
    let inventory = provider_inventory(&profile, &key_env, req.models_endpoint.as_deref()).await?;
    let model_present = req
        .model
        .as_ref()
        .map(|model| inventory.models.iter().any(|id| id == model));
    Ok(Json(ProviderTestResponse {
        status: "pass".to_string(),
        provider: profile.name,
        provider_type: Some(profile.provider_type),
        wire_protocol: Some(profile.wire_protocol),
        api_base: profile.api_base,
        key_env,
        key_present: inventory.key_present,
        model: req.model,
        model_present,
        models_count: inventory.models.len(),
    }))
}

#[utoipa::path(
    get,
    path = "/jobs/{job_id}/events",
    tag = docs::JOB_EVENTS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID"),
        ("after" = Option<u64>, Query, description = "Replay only events with seq greater than this value")
    ),
    responses(
        (status = 200, description = "Server-Sent Events stream. Each frame carries `seq` in the SSE `id:` field, the variant name in `event:`, and a `data:` body of `{\"v\": PROTOCOL_VERSION, ...StreamEvent}` — the protocol version first, then the event's own fields flattened alongside `type`.", body = JobStreamEvent, content_type = "text/event-stream"),
        (status = 400, description = "Invalid Last-Event-ID header", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Failed to load persisted events", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn job_events(
    State(state): State<ApiState>,
    Path(job_id): Path<JobId>,
    Query(query): Query<JobEventsQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, std::io::Error>>>, ApiError> {
    let after = query
        .after
        .or(parse_last_event_id(&headers)?)
        .unwrap_or_default();

    let Some(record) = live_job(&state, job_id).await else {
        let replay_events = persisted_job_events(&state, job_id, after).await?;
        let stream = futures::stream::iter(replay_events)
            .filter_map(|event| futures::future::ready(sse_event(event).ok()))
            .map(Ok)
            .boxed();
        return Ok(Sse::new(stream).keep_alive(KeepAlive::default()));
    };

    let live_rx = record.tx.subscribe();
    let (existing, status) = persisted_or_live_events(&state, &record, after).await?;
    let events = replay_and_live_job_event_stream(existing, status, live_rx, after);
    let stream = live_job_sse_stream(events, record);

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn live_job_sse_stream(
    events: futures::stream::BoxStream<'static, JobStreamEvent>,
    record: Arc<JobRecord>,
) -> futures::stream::BoxStream<'static, Result<Event, std::io::Error>> {
    futures::stream::unfold((events, record, false, false), |(mut events, record, mut settled, failed)| async move {
        if failed {
            return None;
        }
        loop {
            tokio::select! {
                biased;
                event = events.next() => {
                    match event {
                        Some(event) => {
                            if let Ok(frame) = sse_event(event) {
                                return Some((Ok(frame), (events, record, settled, false)));
                            }
                        }
                        None => {
                            let published = record.events.lock().await.iter().any(|stored| matches!(&stored.event, StreamEvent::RunCompleted { .. }));
                            if !published && *record.completion.borrow() {
                                return Some((Err(std::io::Error::other("run artifacts could not be persisted")), (events, record, settled, true)));
                            }
                            return None;
                        }
                    }
                }
                () = wait_for_job_completion(&record), if !settled => {
                    settled = true;
                    let published = record.events.lock().await.iter().any(|stored| matches!(&stored.event, StreamEvent::RunCompleted { .. }));
                    if !published {
                        return Some((Err(std::io::Error::other("run artifacts could not be persisted")), (events, record, settled, true)));
                    }
                }
            }
        }
    }).boxed()
}

pub(crate) fn replay_and_live_job_event_stream(
    existing: Vec<JobStreamEvent>,
    status: RunStatus,
    receiver: broadcast::Receiver<JobStreamEvent>,
    after: u64,
) -> futures::stream::BoxStream<'static, JobStreamEvent> {
    let live_terminal_published = is_terminal(&status);
    let replay_events: Vec<_> = existing
        .into_iter()
        .filter(|event| event.seq > after)
        .filter(|event| {
            live_terminal_published || !matches!(&event.event, StreamEvent::RunCompleted { .. })
        })
        .collect();
    let replay_has_terminal = replay_events
        .iter()
        .any(|event| matches!(&event.event, StreamEvent::RunCompleted { .. }));
    let replay_high_water = replay_events.last().map(|event| event.seq).unwrap_or(after);
    let replay = futures::stream::iter(replay_events);
    let live = if replay_has_terminal || live_terminal_published {
        futures::stream::empty().boxed()
    } else {
        live_job_event_stream(receiver, replay_high_water)
    };
    replay.chain(live).boxed()
}

pub(crate) fn live_job_event_stream(
    receiver: broadcast::Receiver<JobStreamEvent>,
    after: u64,
) -> futures::stream::BoxStream<'static, JobStreamEvent> {
    futures::stream::unfold(
        (receiver, false),
        move |(mut receiver, completed)| async move {
            if completed {
                return None;
            }
            loop {
                match receiver.recv().await {
                    Ok(event) => {
                        let completed = matches!(&event.event, StreamEvent::RunCompleted { .. });
                        if event.seq > after {
                            return Some((event, (receiver, completed)));
                        }
                        if completed {
                            return None;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    )
    .boxed()
}

#[utoipa::path(
    get,
    path = "/jobs/{job_id}/state",
    tag = docs::JOBS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID")
    ),
    responses(
        (status = 200, description = "Current or persisted job state", body = JobStateResponse, content_type = "application/json"),
        (status = 404, description = "Job not found", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Failed to load persisted job state", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn job_state(
    State(state): State<ApiState>,
    Path(job_id): Path<JobId>,
) -> Result<Json<JobStateResponse>, ApiError> {
    if let Some(record) = live_job(&state, job_id).await {
        return Ok(Json(job_state_response(&record).await));
    }
    Ok(Json(persisted_job_state_response(&state, job_id).await?))
}

#[utoipa::path(
    post,
    path = "/jobs/{job_id}/cancel",
    tag = docs::JOBS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID")
    ),
    responses(
        (status = 200, description = "Job state after cancellation request", body = JobStateResponse, content_type = "application/json"),
        (status = 404, description = "Live job not found", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn cancel_job(
    State(state): State<ApiState>,
    Path(job_id): Path<JobId>,
) -> Result<Json<JobStateResponse>, ApiError> {
    let record = find_job(&state, job_id).await?;
    let current_status = record.status.lock().await.clone();
    if is_terminal(&current_status) {
        wait_for_job_completion(&record).await;
        return Ok(Json(job_state_response(&record).await));
    }

    record.cancel_token.cancel();
    let state_store = state_store_for_record(&record);
    reject_pending_approvals(&record, &state_store.index).await;
    reject_pending_plan_approvals(&record).await;
    reject_pending_inputs(&record, &state_store.index).await;
    wait_for_job_completion(&record).await;

    Ok(Json(job_state_response(&record).await))
}

#[utoipa::path(
    post,
    path = "/jobs/{job_id}/subagents/{call_id}/stop",
    tag = docs::JOBS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID"),
        ("call_id" = String, Path, description = "Parent task tool-call ULID")
    ),
    responses(
        (status = 200, description = "Job state after the subagent stop request", body = JobStateResponse, content_type = "application/json"),
        (status = 404, description = "Live job or live subagent not found", body = ApiErrorResponse, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = ApiErrorResponse, content_type = "application/json")
    )
)]
pub(crate) async fn stop_subagent(
    State(state): State<ApiState>,
    Path((job_id, call_id)): Path<(JobId, CallId)>,
) -> Result<Json<JobStateResponse>, ApiError> {
    let record = find_job(&state, job_id).await?;
    // Child-scoped cancel only: the parent run and its `task` tool call keep
    // going — the sub-run surfaces `subagent run was cancelled` as that one
    // call's tool error rather than taking the job down with it.
    if !record.subagents.cancel(&call_id) {
        return Err(ApiError::not_found_with_code(
            "subagent_not_found",
            "no live subagent for this call id",
        ));
    }
    Ok(Json(job_state_response(&record).await))
}

#[utoipa::path(
    post,
    path = "/jobs/{job_id}/approvals/{call_id}",
    tag = docs::APPROVALS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID"),
        ("call_id" = String, Path, description = "Tool call ULID")
    ),
    request_body = SubmitApprovalRequest,
    responses(
        (status = 200, description = "Job state after resolving approval", body = JobStateResponse, content_type = "application/json"),
        (status = 404, description = "Job or pending approval not found", body = serde_json::Value, content_type = "application/json"),
        (status = 409, description = "Approval responder is no longer live", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn submit_approval(
    State(state): State<ApiState>,
    Path((job_id, call_id)): Path<(JobId, CallId)>,
    body: Result<Json<SubmitApprovalRequest>, JsonRejection>,
) -> Result<Json<JobStateResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_APPROVAL_BODY_MESSAGE)?;
    let feedback = req
        .feedback
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if feedback.is_some_and(|s| {
        s.len() > 4096 || s.contains('\0') || req.decision != ApprovalDecision::Reject
    }) {
        return Err(ApiError::bad_request(
            "rejection feedback must be at most 4096 bytes and contain no NUL",
        ));
    }
    let feedback = feedback.map(|s| rove_foundation::secrets::registry().redact_text(s));
    let record = find_job(&state, job_id).await?;
    let mut pending_guard = record.pending_approvals.lock().await;
    let pending = pending_guard
        .get(&call_id)
        .ok_or_else(|| ApiError::not_found("pending approval not found"))?;
    if pending.tx.is_closed() || record.cancel_token.is_cancelled() {
        pending_guard.remove(&call_id);
        drop(pending_guard);
        state_store_for_record(&record)
            .index
            .record_approval_decision_async(
                call_id,
                "cancelled".into(),
                "job_responder_lost".into(),
            )
            .await
            .map_err(|_| ApiError::internal("could not persist cancelled approval"))?;
        return Err(ApiError::conflict(
            "approval is no longer awaiting a response",
        ));
    }
    if let Some(choice) = &req.rule {
        if req.decision != ApprovalDecision::Approve {
            return Err(ApiError::bad_request(
                "only an approval can create an allow rule",
            ));
        }
        pending
            .request
            .rule_grant
            .as_ref()
            .ok_or_else(|| ApiError::conflict("scoped approval rules are unavailable"))?
            .grant(choice)
            .map_err(|_| {
                ApiError::bad_request("approval rule is invalid or could not be stored")
            })?;
    }
    let pending = pending_guard
        .remove(&call_id)
        .expect("pending entry checked under lock");
    drop(pending_guard);
    let index = state_store_for_record(&record).index;
    index
        .record_approval_resolution_async(
            call_id,
            approval_status(req.decision).to_string(),
            "job_api".to_string(),
            feedback.clone(),
        )
        .await
        .map_err(|err| ApiError::internal(format!("failed to persist approval decision: {err}")))?;
    if pending
        .tx
        .send(rove_foundation::types::ToolApprovalResolution {
            decision: req.decision,
            feedback,
        })
        .is_err()
    {
        if let Err(err) = index
            .record_approval_decision_async(
                call_id,
                "cancelled".to_string(),
                "job_responder_lost".to_string(),
            )
            .await
        {
            tracing::warn!(job_id = %job_id, call_id = %call_id, "failed to mark stale approval cancelled: {err}");
        }
        return Err(ApiError::conflict(
            "approval is no longer awaiting a response",
        ));
    }
    Ok(Json(job_state_response(&record).await))
}

#[utoipa::path(
    post,
    path = "/jobs/{job_id}/plan-approvals/{approval_id}",
    tag = docs::APPROVALS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID"),
        ("approval_id" = String, Path, description = "Pending plan-approval ULID")
    ),
    request_body = SubmitPlanApprovalRequest,
    responses(
        (status = 200, description = "Job state after resolving the plan gate", body = JobStateResponse, content_type = "application/json"),
        (status = 400, description = "Unknown plan-approval mode", body = serde_json::Value, content_type = "application/json"),
        (status = 404, description = "Job or pending plan approval not found", body = serde_json::Value, content_type = "application/json"),
        (status = 409, description = "Plan-approval responder is no longer live", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn submit_plan_approval(
    State(state): State<ApiState>,
    Path((job_id, approval_id)): Path<(JobId, CallId)>,
    body: Result<Json<SubmitPlanApprovalRequest>, JsonRejection>,
) -> Result<Json<JobStateResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_APPROVAL_BODY_MESSAGE)?;
    let record = find_job(&state, job_id).await?;
    let pending = record
        .pending_plan_approvals
        .lock()
        .await
        .remove(&approval_id)
        .ok_or_else(|| ApiError::not_found("pending plan approval not found"))?;
    let mode_str = req
        .mode
        .as_deref()
        .map(|mode| mode.trim().to_ascii_lowercase())
        .filter(|mode| !mode.is_empty());
    let action = match req.action {
        Some(action) => Some(action),
        None => match mode_str.as_deref() {
            Some("reject") => Some(rove_foundation::types::PlanApprovalAction::Reject),
            Some("revise") => Some(rove_foundation::types::PlanApprovalAction::Revise),
            Some("end_discussion") => {
                Some(rove_foundation::types::PlanApprovalAction::EndDiscussion)
            }
            Some(_) => Some(rove_foundation::types::PlanApprovalAction::Approve),
            None => None,
        },
    };
    let Some(action) = action else {
        return Err(restore_unknown_plan_approval_mode(
            &record,
            approval_id,
            pending,
            "mode or action must be specified",
        )
        .await);
    };
    if !pending.request.actions.is_empty() && !pending.request.actions.contains(&action) {
        return Err(restore_unknown_plan_approval_mode(
            &record,
            approval_id,
            pending,
            "plan approval action is not accepted by this gate",
        )
        .await);
    }
    let feedback = match build_plan_feedback(req.feedback, req.step_comments, &pending.request.plan)
    {
        Ok(feedback) => feedback,
        Err(error) => {
            record
                .pending_plan_approvals
                .lock()
                .await
                .insert(approval_id, pending);
            return Err(error);
        }
    };
    // A mode that was not offered would let a caller approve a plan into a
    // policy the gate never advertised — reject it rather than silently
    // widening the run's permissions.
    let decision = match action {
        rove_foundation::types::PlanApprovalAction::Approve => {
            let policy = mode_str.as_deref().and_then(|mode| {
                pending
                    .request
                    .offered_modes
                    .iter()
                    .copied()
                    .find(|policy| approval_policy_name(*policy) == mode)
            });
            let Some(policy) = policy else {
                // Restore the pending entry so the caller can answer with a valid
                // mode rather than losing the gate to a typo.
                return Err(restore_unknown_plan_approval_mode(
                    &record,
                    approval_id,
                    pending,
                    "mode must be one of the offered modes",
                )
                .await);
            };
            PlanApprovalDecision::Approve(policy, feedback)
        }
        rove_foundation::types::PlanApprovalAction::Revise => {
            PlanApprovalDecision::Revise(feedback)
        }
        rove_foundation::types::PlanApprovalAction::EndDiscussion => {
            PlanApprovalDecision::EndDiscussion(feedback)
        }
        rove_foundation::types::PlanApprovalAction::Reject => {
            PlanApprovalDecision::Reject(feedback)
        }
    };
    if pending.tx.send(decision).is_err() {
        return Err(ApiError::conflict(
            "plan approval is no longer awaiting a response",
        ));
    }
    Ok(Json(job_state_response(&record).await))
}

async fn restore_unknown_plan_approval_mode(
    record: &JobRecord,
    approval_id: CallId,
    pending: PendingPlanApproval,
    message: &str,
) -> ApiError {
    record
        .pending_plan_approvals
        .lock()
        .await
        .insert(approval_id, pending);
    ApiError::not_found_with_code("unknown_plan_approval_mode", message)
}

fn build_plan_feedback(
    feedback: Option<String>,
    step_comments: Option<Vec<rove_foundation::types::PlanStepComment>>,
    plan: &rove_foundation::types::TaskPlan,
) -> Result<Option<rove_foundation::types::PlanApprovalFeedback>, ApiError> {
    let feedback = feedback
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let step_comments = step_comments.unwrap_or_default();
    let invalid = feedback.is_some_and(invalid_plan_review_field)
        || step_comments.len() > MAX_PLAN_REVIEW_STEP_COMMENTS
        || step_comments.iter().any(|comment| {
            comment.step_id.trim() != comment.step_id
                || comment.step_id.is_empty()
                || comment.step_id.len() > MAX_PLAN_REVIEW_STEP_ID_BYTES
                || comment.step_id.contains('\0')
                || !plan.steps.iter().any(|step| step.id == comment.step_id)
                || invalid_plan_review_field(&comment.comment)
        });
    if invalid {
        return Err(ApiError::bad_request(
            "plan review feedback or step comments are invalid or exceed their limits",
        ));
    }
    let total_bytes = step_comments
        .iter()
        .fold(feedback.map_or(0, str::len), |total, comment| {
            total
                .saturating_add(comment.step_id.len())
                .saturating_add(comment.comment.len())
        });
    if total_bytes > MAX_PLAN_REVIEW_BYTES {
        return Err(ApiError::bad_request(
            "plan review feedback or step comments are invalid or exceed their limits",
        ));
    }
    let secrets = rove_foundation::secrets::registry();
    let feedback = feedback.map(|text| secrets.redact_text(text));
    let step_comments = step_comments
        .into_iter()
        .map(|comment| rove_foundation::types::PlanStepComment {
            step_id: comment.step_id,
            comment: secrets.redact_text(&comment.comment),
        })
        .collect::<Vec<_>>();
    if feedback.is_none() && step_comments.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rove_foundation::types::PlanApprovalFeedback {
            feedback,
            step_comments,
        }))
    }
}

fn invalid_plan_review_field(value: &str) -> bool {
    value.len() > MAX_PLAN_REVIEW_FIELD_BYTES || value.contains('\0')
}

fn approval_policy_name(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::Ask => "ask",
        ApprovalPolicy::Auto => "auto",
        ApprovalPolicy::Never => "never",
    }
}

#[utoipa::path(
    post,
    path = "/jobs/{job_id}/inputs/{input_id}",
    tag = docs::APPROVALS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("job_id" = String, Path, description = "Job ULID"),
        ("input_id" = String, Path, description = "Pending input ULID")
    ),
    request_body = SubmitInputRequest,
    responses(
        (status = 200, description = "Job state after answering input request", body = JobStateResponse, content_type = "application/json"),
        (status = 404, description = "Job or pending input not found", body = serde_json::Value, content_type = "application/json"),
        (status = 409, description = "Input responder is no longer live", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Internal runtime error", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn submit_input(
    State(state): State<ApiState>,
    Path((job_id, input_id)): Path<(JobId, CallId)>,
    body: Result<Json<SubmitInputRequest>, JsonRejection>,
) -> Result<Json<JobStateResponse>, ApiError> {
    let req = json_body(body, "bad_request", INVALID_INPUT_BODY_MESSAGE)?;
    let record = find_job(&state, job_id).await?;
    let pending = record
        .pending_inputs
        .lock()
        .await
        .remove(&input_id)
        .ok_or_else(|| ApiError::not_found("pending input not found"))?;
    let index = state_store_for_record(&record).index;
    index
        .mark_pending_input_status_async(input_id, "answered".to_string())
        .await
        .map_err(|err| ApiError::internal(format!("failed to persist input answer: {err}")))?;
    if pending.tx.send(req.answer).is_err() {
        if let Err(err) = index
            .mark_pending_input_status_async(input_id, "cancelled".to_string())
            .await
        {
            tracing::warn!(job_id = %job_id, input_id = %input_id, "failed to mark stale input cancelled: {err}");
        }
        return Err(ApiError::conflict("input is no longer awaiting a response"));
    }
    Ok(Json(job_state_response(&record).await))
}

#[utoipa::path(
    get,
    path = "/runs",
    tag = docs::RUNS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("limit" = Option<usize>, Query, description = "Maximum number of run summaries to return")
    ),
    responses(
        (status = 200, description = "Recent run summaries", body = ListRunsResponse, content_type = "application/json"),
        (status = 500, description = "Failed to list runs", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn list_runs(
    State(state): State<ApiState>,
    Query(query): Query<RunsQuery>,
) -> Result<Json<ListRunsResponse>, ApiError> {
    let state_store = state_store_for_api(&state);
    let records = state_store
        .index
        .list_run_records_async(query.limit.unwrap_or(50))
        .await
        .map_err(ApiError::internal)?;
    let mut runs = Vec::with_capacity(records.len());
    for record in records {
        let mut status = run_status_from_index(&record.status);
        let terminal = load_persisted_terminal_event(&state_store.index, record.run_id)
            .await
            .map_err(ApiError::internal)?;
        let incomplete = match terminal {
            Some(terminal) => {
                !runtime_run_terminal_is_durable(&state_store, &record, &terminal).await
            }
            None => status == RunStatus::Done,
        };
        if incomplete {
            status = RunStatus::Error;
        }
        let has_report = match &record.report_path {
            Some(path) => tokio::fs::metadata(path)
                .await
                .is_ok_and(|metadata| metadata.is_file()),
            None => false,
        };
        runs.push(RunSummaryResponse {
            run_id: record.run_id,
            session_id: record.session_id,
            job_id: record.job_id,
            status,
            last_event_seq: record.last_event_seq,
            has_report,
        });
    }
    Ok(Json(ListRunsResponse { runs }))
}

#[utoipa::path(
    get,
    path = "/runs/{run_id}/report",
    tag = docs::RUNS_TAG,
    security(("BearerAuth" = [])),
    params(
        ("run_id" = String, Path, description = "Run ULID")
    ),
    responses(
        (status = 200, description = "Persisted run report", body = serde_json::Value, content_type = "application/json"),
        (status = 404, description = "Run report not found", body = serde_json::Value, content_type = "application/json"),
        (status = 500, description = "Failed to load run report", body = serde_json::Value, content_type = "application/json")
    )
)]
pub(crate) async fn run_report(
    State(state): State<ApiState>,
    Path(run_id): Path<RunId>,
) -> Result<Json<rove_state::state::report::RunReport>, ApiError> {
    let state_store = state_store_for_api(&state);
    let report = state_store
        .load_report(run_id)
        .await
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => ApiError::not_found("run report not found"),
            _ => ApiError::internal(err),
        })?;
    Ok(Json(report))
}

pub(crate) async fn prepare_job_launch(
    state: &ApiState,
    req: &CreateJobRequest,
) -> Result<JobLaunch, ApiError> {
    match req.product_session_id.as_ref() {
        Some(product_session_id) => {
            let approval_policy =
                resolve_product_job_approval_policy(state, product_session_id).await?;
            prepare_product_job_launch(state, req, product_session_id, approval_policy).await
        }
        None => {
            let approval_policy = req.approval.unwrap_or(ApprovalPolicy::Ask);
            prepare_generic_job_launch(state, req, approval_policy).await
        }
    }
}

pub(crate) async fn resolve_product_job_approval_policy(
    state: &ApiState,
    product_session_id: &ProductSessionId,
) -> Result<ApprovalPolicy, ApiError> {
    if let Some(delivery) = state.inner.delivery.as_ref()
        && let Some(worktree) = delivery
            .get_worktree_by_session(product_session_id.to_string())
            .await?
        && let Some(preference) = worktree.approval_policy
    {
        return Ok(match preference {
            ProductApprovalPreference::Ask => ApprovalPolicy::Ask,
            ProductApprovalPreference::Auto => ApprovalPolicy::Auto,
            ProductApprovalPreference::Never => ApprovalPolicy::Never,
        });
    }
    let store = state.product_store()?;
    let preference = store.get_preferences().await?.default_approval_policy;
    Ok(match preference {
        ProductApprovalPreference::Ask => ApprovalPolicy::Ask,
        ProductApprovalPreference::Auto => ApprovalPolicy::Auto,
        ProductApprovalPreference::Never => ApprovalPolicy::Never,
    })
}

pub(crate) async fn prepare_generic_job_launch(
    state: &ApiState,
    req: &CreateJobRequest,
    approval_policy: ApprovalPolicy,
) -> Result<JobLaunch, ApiError> {
    let (workspace, config) = workspace_and_config_for_create_job(state, req)?;
    let state_store = state_store_for_parts(&workspace, &config, state.inner._ownership.clone());
    let resume_state = resolve_resume_state(&state_store, req.resume.as_deref())
        .await
        .map_err(|err| ApiError::bad_request(err.to_string()))?;
    if req.resume.is_some() && resume_state.is_none() {
        return Err(ApiError::bad_request(
            "nothing to resume in this workspace; hard resume requires durable task_state under the requested workspace root",
        ));
    }

    let mut resume_claim = claim_runtime_resume(&state_store, resume_state.as_ref(), false).await?;
    let session_id = resume_state
        .as_ref()
        .map(|task_state| task_state.session_id)
        .unwrap_or_else(SessionId::new);
    let job_id = resume_state
        .as_ref()
        .map(|task_state| task_state.job_id)
        .unwrap_or_else(JobId::new);
    let resumed_from_run_id = resume_state.as_ref().map(|task_state| task_state.run_id);
    let record = new_job_record(NewJobRecord {
        state,
        workspace,
        config,
        request: req,
        message_override: None,
        content_blocks: Vec::new(),
        session_id,
        job_id,
        resume_state,
        resumed_from_run_id,
        product_session_id: None,
        product_store: None,
        attachment_storage: None,
        product_model_config: None,
        run_model_snapshot: None,
        followup_control_id: None,
    });
    let engine = match assemble_job_engine(
        state,
        &record.message,
        req,
        Arc::clone(&record),
        approval_policy,
    )
    .await
    {
        Ok(engine) => engine,
        Err(error) => {
            release_runtime_resume_claim(&state_store, resume_claim.take()).await;
            tracing::warn!(job_id = %record.job_id, "failed to assemble job engine: {error}");
            return Err(ApiError::agent_engine_assembly(&error));
        }
    };
    let run = match state_store.start_run_with_resume_link(
        record.session_id,
        record.job_id,
        record.run_id,
        record.resumed_from_run_id,
    ) {
        Ok(run) => run,
        Err(error) => {
            release_runtime_resume_claim(&state_store, resume_claim.take()).await;
            return Err(ApiError::internal(error));
        }
    };

    Ok(JobLaunch {
        record,
        engine,
        run,
        product_turn: None,
        startup_events: Vec::new(),
    })
}

pub(crate) async fn prepare_product_job_launch(
    state: &ApiState,
    req: &CreateJobRequest,
    product_session_id: &ProductSessionId,
    approval_policy: ApprovalPolicy,
) -> Result<JobLaunch, ApiError> {
    let store = state.product_store()?;
    let claim = store.claim_session_turn(product_session_id).await?;
    prepare_claimed_product_job_launch(
        state,
        req,
        product_session_id,
        store,
        claim,
        approval_policy,
        None,
    )
    .await
}
