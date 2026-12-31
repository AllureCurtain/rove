//! Per-session usage, cost, and context aggregation.
//!
//! Token totals come from durable runtime `report.json` files for each product
//! run binding. Cost uses the pricing snapshot frozen on the product run model
//! row at claim/bind time so later rate-table edits never rewrite old runs.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use utoipa::IntoParams;

use rove_foundation::types::{PromptCompactionMode, RunId};
use rove_state::state::report::RunReport;
use rove_state::task_state::TaskState;

use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};
use rove_product_store::pricing::{CostBreakdown, PricingAvailability, PricingSnapshot, round_usd};
use rove_product_store::{MAX_PRODUCT_USAGE_RANGE_DAYS, ProductErrorCode};

use super::{
    ProductContextOccupancy, ProductCostBreakdown, ProductModelUsage, ProductPricingAvailability,
    ProductRunUsage, ProductSessionId, ProductSessionRunModelView, ProductSessionUsageResponse,
    ProductUsage, ProductUsageDay, ProductUsageResponse,
};

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/usage",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path, description = "Product session id")),
    responses(
        (status = 200, description = "Aggregate usage, cost, and context occupancy", body = ProductSessionUsageResponse),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 500, description = "Product store or runtime report operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_session_usage(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
) -> Result<Json<ProductSessionUsageResponse>, ApiError> {
    Ok(Json(load_product_session_usage(&state, &session_id).await?))
}

pub(crate) async fn load_product_session_usage(
    state: &ApiState,
    session_id: &ProductSessionId,
) -> Result<ProductSessionUsageResponse, ApiError> {
    let store = state.product_store()?;
    let context = store.get_session_context(session_id).await?;
    let bindings = store.list_run_bindings(session_id).await?;
    let run_models = store.list_session_run_models(session_id).await?;
    let state_store = state.product_state_store_for_product_workspace(&context.workspace)?;

    let mut partial_reasons = Vec::new();
    let mut loaded = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let snapshot = run_models
            .iter()
            .find(|model| model.runtime_run_id == binding.runtime_run_id)
            .cloned();
        let report = match state_store.load_report(binding.runtime_run_id).await {
            Ok(report) => Some(report),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                partial_reasons.push(format!(
                    "run {}: report.json missing",
                    binding.runtime_run_id
                ));
                None
            }
            Err(error) => {
                partial_reasons.push(format!(
                    "run {}: report.json unreadable ({error})",
                    binding.runtime_run_id
                ));
                None
            }
        };
        let task_state = match state_store.load_task_state(binding.runtime_run_id).await {
            Ok(task_state) => Some(task_state),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                partial_reasons.push(format!(
                    "run {}: task_state.json missing; compaction evidence unavailable",
                    binding.runtime_run_id
                ));
                None
            }
            Err(error) => {
                partial_reasons.push(format!(
                    "run {}: task_state.json unreadable; compaction evidence unavailable ({error})",
                    binding.runtime_run_id
                ));
                None
            }
        };
        loaded.push(LoadedRun {
            ordinal: binding.ordinal,
            runtime_run_id: binding.runtime_run_id,
            report,
            task_state,
            snapshot,
        });
    }

    let (totals, totals_cost, latest_context, runs, extra_reasons) = aggregate_loaded_runs(loaded);
    partial_reasons.extend(extra_reasons);

    Ok(ProductSessionUsageResponse {
        product_session_id: session_id.clone(),
        totals,
        totals_cost,
        latest_context,
        runs,
        partial_reasons,
    })
}

struct LoadedRun {
    ordinal: u64,
    runtime_run_id: RunId,
    report: Option<RunReport>,
    task_state: Option<TaskState>,
    snapshot: Option<ProductSessionRunModelView>,
}

fn aggregate_loaded_runs(
    loaded: Vec<LoadedRun>,
) -> (
    ProductUsage,
    Option<ProductCostBreakdown>,
    Option<ProductContextOccupancy>,
    Vec<ProductRunUsage>,
    Vec<String>,
) {
    let mut totals = ProductUsage::default();
    let mut sum_cost: Option<CostBreakdown> = None;
    let mut cost_incomplete = false;
    let mut pricing_source: Option<String> = None;
    let mut pricing_version: Option<String> = None;
    let mut mixed_pricing_meta = false;
    let mut runs = Vec::new();
    let mut latest_context: Option<(u64, ProductContextOccupancy)> = None;
    let mut extra_reasons = Vec::new();

    for item in loaded {
        let Some(report) = item.report.as_ref() else {
            cost_incomplete = true;
            continue;
        };

        totals.prompt_tokens = totals
            .prompt_tokens
            .saturating_add(report.total_usage.prompt_tokens);
        totals.completion_tokens = totals
            .completion_tokens
            .saturating_add(report.total_usage.completion_tokens);
        totals.total_tokens = totals
            .total_tokens
            .saturating_add(report.total_usage.total_tokens);
        totals.cached_tokens = totals
            .cached_tokens
            .saturating_add(report.total_usage.cached_tokens);
        totals.cache_creation_tokens = totals
            .cache_creation_tokens
            .saturating_add(report.total_usage.cache_creation_tokens);

        let usage = ProductUsage {
            prompt_tokens: report.total_usage.prompt_tokens,
            completion_tokens: report.total_usage.completion_tokens,
            total_tokens: report.total_usage.total_tokens,
            cached_tokens: report.total_usage.cached_tokens,
            cache_creation_tokens: report.total_usage.cache_creation_tokens,
        };
        let context =
            context_from_sources(report, item.task_state.as_ref(), item.snapshot.as_ref());
        if let Some(context) = context.clone() {
            match &latest_context {
                Some((ordinal, _)) if *ordinal >= item.ordinal => {}
                _ => latest_context = Some((item.ordinal, context)),
            }
        }

        let (cost, snapshot_meta) = cost_for_run(&item, report, &mut extra_reasons);
        if let Some((source, version)) = snapshot_meta {
            match (&pricing_source, &pricing_version) {
                (None, None) => {
                    pricing_source = Some(source);
                    pricing_version = Some(version);
                }
                (Some(existing_source), Some(existing_version))
                    if existing_source == &source && existing_version == &version => {}
                _ => mixed_pricing_meta = true,
            }
        }
        match &cost {
            Some(value) => add_cost(&mut sum_cost, value),
            None => cost_incomplete = true,
        }

        runs.push(ProductRunUsage {
            runtime_run_id: item.runtime_run_id,
            ordinal: item.ordinal,
            model: item
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.model.clone())
                .unwrap_or_else(|| report.model_id.clone()),
            usage,
            cost: cost.as_ref().map(to_contract_cost),
            context,
            steps: report.steps,
            tool_calls: report.tool_calls,
        });
    }

    let totals_cost = if cost_incomplete {
        Some(ProductCostBreakdown {
            currency: "USD".to_string(),
            availability: ProductPricingAvailability::Unpriced,
            total_usd: None,
            prompt_usd: None,
            completion_usd: None,
            cache_read_usd: None,
            pricing_source: if mixed_pricing_meta {
                None
            } else {
                pricing_source
            },
            pricing_version: if mixed_pricing_meta {
                None
            } else {
                pricing_version
            },
        })
    } else {
        sum_cost.map(|value| {
            let mut contract = to_contract_cost(&value);
            if !mixed_pricing_meta {
                contract.pricing_source = pricing_source;
                contract.pricing_version = pricing_version;
            }
            contract
        })
    };

    (
        totals,
        totals_cost,
        latest_context.map(|(_, context)| context),
        runs,
        extra_reasons,
    )
}

fn cost_for_run(
    item: &LoadedRun,
    report: &RunReport,
    extra_reasons: &mut Vec<String>,
) -> (Option<CostBreakdown>, Option<(String, String)>) {
    cost_for_run_parts(
        item.runtime_run_id,
        item.snapshot.as_ref(),
        report,
        extra_reasons,
    )
}

fn context_from_sources(
    report: &RunReport,
    task_state: Option<&TaskState>,
    snapshot: Option<&ProductSessionRunModelView>,
) -> Option<ProductContextOccupancy> {
    let latest = report.prompt_builds.last();
    let checkpoint = task_state.and_then(|state| state.checkpoint.as_ref());
    if latest.is_none() && checkpoint.is_none() {
        return None;
    }
    let compaction = checkpoint.map(|checkpoint| &checkpoint.compaction);
    Some(ProductContextOccupancy {
        token_estimate: latest
            .map(|metadata| metadata.token_estimate)
            .or_else(|| checkpoint.map(|checkpoint| checkpoint.token_estimate))
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(u64::MAX),
        context_window: snapshot.and_then(|snapshot| snapshot.context_window),
        estimate_kind: "heuristic_char_div4".to_string(),
        included_history_messages: latest
            .map(|metadata| metadata.included_history_messages)
            .or_else(|| checkpoint.map(|checkpoint| checkpoint.preserved_tail.len()))
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(u64::MAX),
        dropped_history_messages: latest
            .map(|metadata| metadata.dropped_history_messages)
            .or_else(|| checkpoint.map(|checkpoint| checkpoint.compacted_history_messages))
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or(u64::MAX),
        compaction_mode: compaction.map(|state| compaction_mode_name(&state.mode).to_string()),
        compaction_degraded: compaction.is_some_and(|state| state.degraded),
        compaction_auto_triggered: compaction.is_some_and(|state| state.auto_triggered),
        compacted_history_messages: checkpoint
            .and_then(|checkpoint| u64::try_from(checkpoint.compacted_history_messages).ok())
            .unwrap_or(0),
        compaction_source_messages: compaction
            .and_then(|state| u64::try_from(state.source_message_count).ok())
            .unwrap_or(0),
        compaction_prompt_version: compaction.and_then(|state| state.prompt_version.clone()),
        prompt_hash: latest.map(|metadata| metadata.prompt_hash.clone()),
    })
}

/// Wire name of a persisted compaction mode.
///
/// Shared with the manual-compaction route so the mode a session reports in its
/// context occupancy and the mode `/compact` answers with cannot drift apart.
pub(super) fn compaction_mode_name(mode: &PromptCompactionMode) -> &'static str {
    match mode {
        PromptCompactionMode::None => "none",
        PromptCompactionMode::Deterministic => "deterministic",
        PromptCompactionMode::ModelGenerated => "model_generated",
        PromptCompactionMode::Automatic => "automatic",
        PromptCompactionMode::Degraded => "degraded",
        PromptCompactionMode::Disabled => "disabled",
    }
}

fn add_cost(acc: &mut Option<CostBreakdown>, value: &CostBreakdown) {
    match acc {
        Some(existing) => {
            existing.total_usd += value.total_usd;
            existing.prompt_usd += value.prompt_usd;
            existing.completion_usd += value.completion_usd;
            existing.cache_read_usd += value.cache_read_usd;
            if existing.availability != value.availability {
                existing.availability = PricingAvailability::Priced;
            }
        }
        None => *acc = Some(value.clone()),
    }
}

fn to_contract_cost(value: &CostBreakdown) -> ProductCostBreakdown {
    let availability = match value.availability {
        PricingAvailability::Priced => ProductPricingAvailability::Priced,
        PricingAvailability::LocalZero => ProductPricingAvailability::LocalZero,
        PricingAvailability::Unpriced => ProductPricingAvailability::Unpriced,
    };
    ProductCostBreakdown {
        currency: value.currency.clone(),
        availability,
        total_usd: Some(round_usd(value.total_usd)),
        prompt_usd: Some(round_usd(value.prompt_usd)),
        completion_usd: Some(round_usd(value.completion_usd)),
        cache_read_usd: Some(round_usd(value.cache_read_usd)),
        pricing_source: None,
        pricing_version: None,
    }
}

const DEFAULT_USAGE_RANGE_DAYS: u32 = 30;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ProductUsageQuery {
    /// Window like `30d` covering the last N UTC days including today.
    /// Defaults to `30d`; anything above 400 days is refused.
    #[serde(default)]
    pub range: Option<String>,
}

fn parse_usage_range_days(raw: Option<&str>) -> Result<u32, ApiError> {
    let invalid = || {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "usage range must look like 30d and stay at or below 400d",
        )
    };
    let Some(raw) = raw else {
        return Ok(DEFAULT_USAGE_RANGE_DAYS);
    };
    let trimmed = raw.trim();
    let digits = trimmed.strip_suffix('d').ok_or_else(invalid)?;
    let days: u32 = digits.parse().map_err(|_| invalid())?;
    if days == 0 || days > MAX_PRODUCT_USAGE_RANGE_DAYS {
        return Err(invalid());
    }
    Ok(days)
}

#[utoipa::path(
    get,
    path = "/product/usage",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ProductUsageQuery),
    responses(
        (status = 200, description = "Cross-session token and cost aggregate over a bounded day window", body = ProductUsageResponse),
        (status = 400, description = "Invalid range parameter", body = ApiErrorResponse),
        (status = 500, description = "Product store or runtime report operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_usage(
    State(state): State<ApiState>,
    query: Result<Query<ProductUsageQuery>, QueryRejection>,
) -> Result<Json<ProductUsageResponse>, ApiError> {
    let Query(query) = query.map_err(|_| {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "invalid usage query",
        )
    })?;
    let range_days = parse_usage_range_days(query.range.as_deref())?;
    Ok(Json(load_product_usage(&state, range_days).await?))
}

/// A run report plus the pricing/model facts aggregation needs, gathered from
/// the same sources [`load_product_session_usage`] uses.
struct UsageAggregateRun {
    timestamp: String,
    model: String,
    usage: rove_models::Usage,
    cost: Option<CostBreakdown>,
    pricing_meta: Option<(String, String)>,
}

async fn load_product_usage(
    state: &ApiState,
    range_days: u32,
) -> Result<ProductUsageResponse, ApiError> {
    let store = state.product_store()?;
    let workspaces = store.list_workspaces().await?;

    let end_date = chrono::Utc::now().date_naive();
    let start_date = end_date - chrono::Duration::days(i64::from(range_days - 1));

    let mut runs = Vec::new();
    let mut partial_reasons = Vec::new();

    for workspace in workspaces {
        let sessions = store.list_all_sessions(&workspace.id).await?;
        if sessions.is_empty() {
            continue;
        }
        let state_store = state.product_state_store_for_product_workspace(&workspace)?;
        for session in sessions {
            let bindings = store.list_run_bindings(&session.id).await?;
            if bindings.is_empty() {
                continue;
            }
            let run_models = store.list_session_run_models(&session.id).await?;
            for binding in bindings {
                let snapshot = run_models
                    .iter()
                    .find(|model| model.runtime_run_id == binding.runtime_run_id)
                    .cloned();
                let report = match state_store.load_report(binding.runtime_run_id).await {
                    Ok(report) => report,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        partial_reasons.push(format!(
                            "run {}: report.json missing",
                            binding.runtime_run_id
                        ));
                        continue;
                    }
                    Err(error) => {
                        partial_reasons.push(format!(
                            "run {}: report.json unreadable ({error})",
                            binding.runtime_run_id
                        ));
                        continue;
                    }
                };
                let (cost, pricing_meta) = cost_for_run_parts(
                    binding.runtime_run_id,
                    snapshot.as_ref(),
                    &report,
                    &mut partial_reasons,
                );
                runs.push(UsageAggregateRun {
                    timestamp: report.timestamp.clone(),
                    model: snapshot
                        .as_ref()
                        .map(|snapshot| snapshot.model.clone())
                        .unwrap_or_else(|| report.model_id.clone()),
                    usage: report.total_usage,
                    cost,
                    pricing_meta,
                });
            }
        }
    }

    Ok(aggregate_usage_runs(
        runs,
        start_date,
        end_date,
        range_days,
        partial_reasons,
    ))
}

/// [`cost_for_run`] split for the aggregate: the session path needs the
/// `LoadedRun` wrapper for ordinals and context while this path only prices the
/// report against the frozen snapshot, so the shared core takes the pieces.
fn cost_for_run_parts(
    runtime_run_id: RunId,
    snapshot: Option<&ProductSessionRunModelView>,
    report: &RunReport,
    extra_reasons: &mut Vec<String>,
) -> (Option<CostBreakdown>, Option<(String, String)>) {
    if let Some(snapshot) = snapshot {
        if let Some(availability) = snapshot.pricing_availability {
            let pricing = PricingSnapshot {
                source: snapshot.pricing_source.clone().unwrap_or_else(|| {
                    rove_product_store::pricing::BUNDLED_PRICING_SOURCE.to_string()
                }),
                version: snapshot.pricing_version.clone().unwrap_or_else(|| {
                    rove_product_store::pricing::BUNDLED_PRICING_VERSION.to_string()
                }),
                currency: snapshot.pricing_currency.clone().unwrap_or_else(|| {
                    rove_product_store::pricing::BUNDLED_PRICING_CURRENCY.to_string()
                }),
                availability: match availability {
                    ProductPricingAvailability::Priced => PricingAvailability::Priced,
                    ProductPricingAvailability::LocalZero => PricingAvailability::LocalZero,
                    ProductPricingAvailability::Unpriced => PricingAvailability::Unpriced,
                },
                per_mtok_prompt: snapshot.per_mtok_prompt,
                per_mtok_completion: snapshot.per_mtok_completion,
                per_mtok_cache_read: snapshot.per_mtok_cache_read,
            };
            return (
                pricing.cost_for(&report.total_usage),
                Some((pricing.source.clone(), pricing.version.clone())),
            );
        }
        extra_reasons.push(format!(
            "run {runtime_run_id}: historical model snapshot has no pricing fields"
        ));
    } else {
        extra_reasons.push(format!(
            "run {runtime_run_id}: product model snapshot missing; using live bundled rates"
        ));
    }

    // Fallback only when no durable snapshot exists (legacy bindings). Still
    // classify fake models as local-zero rather than inventing commercial rates.
    let live = PricingSnapshot::bundled_for_model(&report.model_id);
    (
        live.cost_for(&report.total_usage),
        Some((live.source.clone(), live.version.clone())),
    )
}

/// Group loaded runs into the per-day series and per-model totals the usage
/// dashboard renders. Pure so the grouping rules are unit-testable without a
/// store or filesystem.
fn aggregate_usage_runs(
    runs: Vec<UsageAggregateRun>,
    start_date: chrono::NaiveDate,
    end_date: chrono::NaiveDate,
    range_days: u32,
    mut partial_reasons: Vec<String>,
) -> ProductUsageResponse {
    let mut days: BTreeMap<chrono::NaiveDate, ProductUsageDay> = BTreeMap::new();
    let mut cursor = start_date;
    while cursor <= end_date {
        days.insert(
            cursor,
            ProductUsageDay {
                date: cursor.format("%Y-%m-%d").to_string(),
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                total_tokens: 0,
            },
        );
        cursor += chrono::Duration::days(1);
    }

    let mut models: BTreeMap<String, ProductModelUsage> = BTreeMap::new();
    let mut totals = ProductUsage::default();
    let mut sum_cost: Option<CostBreakdown> = None;
    let mut cost_incomplete = false;
    let mut pricing_source: Option<String> = None;
    let mut pricing_version: Option<String> = None;
    let mut mixed_pricing_meta = false;
    let mut runs_counted: u64 = 0;

    for run in runs {
        let Some(day) = chrono::DateTime::parse_from_rfc3339(&run.timestamp)
            .ok()
            .map(|stamp| stamp.date_naive())
        else {
            partial_reasons.push(format!(
                "run report timestamp {} unreadable; excluded from day series",
                run.timestamp
            ));
            continue;
        };
        if day < start_date || day > end_date {
            continue;
        }
        runs_counted = runs_counted.saturating_add(1);

        if let Some(entry) = days.get_mut(&day) {
            entry.prompt_tokens = entry
                .prompt_tokens
                .saturating_add(u64::from(run.usage.prompt_tokens));
            entry.completion_tokens = entry
                .completion_tokens
                .saturating_add(u64::from(run.usage.completion_tokens));
            entry.cached_tokens = entry
                .cached_tokens
                .saturating_add(u64::from(run.usage.cached_tokens));
            entry.cache_creation_tokens = entry
                .cache_creation_tokens
                .saturating_add(u64::from(run.usage.cache_creation_tokens));
            entry.total_tokens = entry
                .total_tokens
                .saturating_add(u64::from(run.usage.total_tokens));
        }

        let model_entry = models
            .entry(run.model.clone())
            .or_insert_with(|| ProductModelUsage {
                model: run.model.clone(),
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                cost_usd: None,
            });
        model_entry.prompt_tokens = model_entry
            .prompt_tokens
            .saturating_add(u64::from(run.usage.prompt_tokens));
        model_entry.completion_tokens = model_entry
            .completion_tokens
            .saturating_add(u64::from(run.usage.completion_tokens));
        model_entry.total_tokens = model_entry
            .total_tokens
            .saturating_add(u64::from(run.usage.total_tokens));

        totals.prompt_tokens = totals.prompt_tokens.saturating_add(run.usage.prompt_tokens);
        totals.completion_tokens = totals
            .completion_tokens
            .saturating_add(run.usage.completion_tokens);
        totals.total_tokens = totals.total_tokens.saturating_add(run.usage.total_tokens);
        totals.cached_tokens = totals.cached_tokens.saturating_add(run.usage.cached_tokens);
        totals.cache_creation_tokens = totals
            .cache_creation_tokens
            .saturating_add(run.usage.cache_creation_tokens);

        match &run.cost {
            Some(cost) => {
                add_cost(&mut sum_cost, cost);
                if let Some(model_cost) = model_entry.cost_usd.as_mut() {
                    *model_cost = round_usd(*model_cost + cost.total_usd);
                } else {
                    model_entry.cost_usd = Some(round_usd(cost.total_usd));
                }
            }
            None => cost_incomplete = true,
        }

        if let Some((source, version)) = run.pricing_meta {
            match (&pricing_source, &pricing_version) {
                (None, None) => {
                    pricing_source = Some(source);
                    pricing_version = Some(version);
                }
                (Some(existing_source), Some(existing_version))
                    if existing_source == &source && existing_version == &version => {}
                _ => mixed_pricing_meta = true,
            }
        }
    }

    let models: Vec<ProductModelUsage> = {
        let mut values: Vec<ProductModelUsage> = models.into_values().collect();
        values.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| a.model.cmp(&b.model))
        });
        values
    };

    let totals_cost = if cost_incomplete {
        Some(ProductCostBreakdown {
            currency: "USD".to_string(),
            availability: ProductPricingAvailability::Unpriced,
            total_usd: None,
            prompt_usd: None,
            completion_usd: None,
            cache_read_usd: None,
            pricing_source: if mixed_pricing_meta {
                None
            } else {
                pricing_source
            },
            pricing_version: if mixed_pricing_meta {
                None
            } else {
                pricing_version
            },
        })
    } else {
        sum_cost.map(|value| {
            let mut contract = to_contract_cost(&value);
            if !mixed_pricing_meta {
                contract.pricing_source = pricing_source;
                contract.pricing_version = pricing_version;
            }
            contract
        })
    };

    ProductUsageResponse {
        start_date: start_date.format("%Y-%m-%d").to_string(),
        end_date: end_date.format("%Y-%m-%d").to_string(),
        range_days,
        days: days.into_values().collect(),
        models,
        totals,
        totals_cost,
        runs_counted,
        partial_reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_foundation::root::WorkspaceKind;
    use rove_foundation::types::{JobId, SessionId, TerminationReason};
    use rove_models::Usage;
    use std::path::PathBuf;

    fn make_report(model: &str, prompt: u32, completion: u32, cached: u32) -> RunReport {
        let total = prompt + completion;
        RunReport {
            session_id: SessionId::new(),
            job_id: JobId::new(),
            run_id: RunId::new(),
            workspace_root: PathBuf::from("/tmp/test-ws"),
            workspace_kind: WorkspaceKind::Folder,
            model_id: model.to_string(),
            status: "success".to_string(),
            termination_reason: TerminationReason::Final,
            steps: 1,
            total_usage: Usage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: total,
                cached_tokens: cached,
                cache_creation_tokens: 0,
            },
            tool_calls: 0,
            tool_failures: 0,
            tool_mutations: Vec::new(),
            tool_execution_metadata: Vec::new(),
            prompt_builds: Vec::new(),
            runtime_identity: None,
            step_records: Vec::new(),
            plan_decisions: Vec::new(),
            plan_revisions: Vec::new(),
            execution_lifecycle: Default::default(),
            final_outcome: None,
            tool_artifacts: Vec::new(),
            rejected_tool_artifacts: Vec::new(),
            message_deliveries: Vec::new(),
            output: None,
            timestamp: "2026-08-04T00:00:00Z".to_string(),
        }
    }

    fn snapshot_for(model: &str, run_id: RunId, ordinal: u64) -> ProductSessionRunModelView {
        let pricing = PricingSnapshot::bundled_for_model(model);
        ProductSessionRunModelView {
            product_session_id: ProductSessionId::new(),
            ordinal,
            runtime_run_id: run_id,
            profile_id: None,
            model: model.to_string(),
            reasoning: super::super::ProductReasoningPreference::Default,
            max_steps: 8,
            max_model_turns: None,
            provider_type: None,
            wire_protocol: None,
            endpoint: None,
            catalog_revision: None,
            safe_config_digest: None,
            context_window: rove_product_store::pricing::bundled_context_window(model),
            pricing_source: Some(pricing.source.clone()),
            pricing_version: Some(pricing.version.clone()),
            pricing_currency: Some(pricing.currency.clone()),
            pricing_availability: ProductPricingAvailability::parse(pricing.availability.as_str()),
            per_mtok_prompt: pricing.per_mtok_prompt,
            per_mtok_completion: pricing.per_mtok_completion,
            per_mtok_cache_read: pricing.per_mtok_cache_read,
        }
    }

    #[test]
    fn aggregates_known_model_costs_from_snapshots() {
        let run_one = RunId::new();
        let run_two = RunId::new();
        let mut first = make_report("claude-sonnet-4-5", 1000, 500, 200);
        first.total_usage.cache_creation_tokens = 100;
        let loaded = vec![
            LoadedRun {
                ordinal: 1,
                runtime_run_id: run_one,
                report: Some(first),
                task_state: None,
                snapshot: Some(snapshot_for("claude-sonnet-4-5", run_one, 1)),
            },
            LoadedRun {
                ordinal: 2,
                runtime_run_id: run_two,
                report: Some(make_report("claude-sonnet-4-5", 2000, 1000, 0)),
                task_state: None,
                snapshot: Some(snapshot_for("claude-sonnet-4-5", run_two, 2)),
            },
        ];
        let (totals, totals_cost, _, runs, _) = aggregate_loaded_runs(loaded);
        assert_eq!(totals.prompt_tokens, 3000);
        assert_eq!(totals.completion_tokens, 1500);
        assert_eq!(totals.total_tokens, 4500);
        assert_eq!(totals.cached_tokens, 200);
        assert_eq!(totals.cache_creation_tokens, 100);
        assert_eq!(runs.len(), 2);
        let cost = totals_cost.expect("cost");
        assert_eq!(cost.availability, ProductPricingAvailability::Priced);
        assert_eq!(cost.total_usd, Some(0.03096));
    }

    #[test]
    fn unpriced_model_keeps_token_totals_and_marks_cost_unavailable() {
        let run_one = RunId::new();
        let run_two = RunId::new();
        let loaded = vec![
            LoadedRun {
                ordinal: 1,
                runtime_run_id: run_one,
                report: Some(make_report("claude-sonnet-4-5", 1000, 500, 0)),
                task_state: None,
                snapshot: Some(snapshot_for("claude-sonnet-4-5", run_one, 1)),
            },
            LoadedRun {
                ordinal: 2,
                runtime_run_id: run_two,
                report: Some(make_report("mystery-model-x", 1000, 500, 0)),
                task_state: None,
                snapshot: Some(snapshot_for("mystery-model-x", run_two, 2)),
            },
        ];
        let (totals, totals_cost, _, runs, _) = aggregate_loaded_runs(loaded);
        assert_eq!(totals.prompt_tokens, 2000);
        assert!(runs[0].cost.is_some());
        assert!(runs[1].cost.is_none());
        let cost = totals_cost.expect("envelope");
        assert_eq!(cost.availability, ProductPricingAvailability::Unpriced);
        assert!(cost.total_usd.is_none());
    }

    #[test]
    fn fake_model_is_local_zero_not_unavailable() {
        let run_id = RunId::new();
        let loaded = vec![LoadedRun {
            ordinal: 1,
            runtime_run_id: run_id,
            report: Some(make_report("fake-raw", 100, 50, 0)),
            task_state: None,
            snapshot: Some(snapshot_for("fake-raw", run_id, 1)),
        }];
        let (_, totals_cost, _, runs, _) = aggregate_loaded_runs(loaded);
        let cost = totals_cost.expect("local zero");
        assert_eq!(cost.availability, ProductPricingAvailability::LocalZero);
        assert_eq!(cost.total_usd, Some(0.0));
        assert_eq!(
            runs[0].cost.as_ref().map(|value| value.availability),
            Some(ProductPricingAvailability::LocalZero)
        );
    }

    #[test]
    fn missing_report_does_not_double_count_tokens() {
        let run_id = RunId::new();
        let loaded = vec![
            LoadedRun {
                ordinal: 1,
                runtime_run_id: run_id,
                report: Some(make_report("claude-haiku-4-5", 1000, 1000, 0)),
                task_state: None,
                snapshot: Some(snapshot_for("claude-haiku-4-5", run_id, 1)),
            },
            LoadedRun {
                ordinal: 2,
                runtime_run_id: RunId::new(),
                report: None,
                task_state: None,
                snapshot: None,
            },
        ];
        let (totals, totals_cost, _, runs, _) = aggregate_loaded_runs(loaded);
        assert_eq!(totals.prompt_tokens, 1000);
        assert_eq!(runs.len(), 1);
        assert!(totals_cost.expect("partial").total_usd.is_none());
    }

    #[test]
    fn context_projects_frozen_window_and_compaction_checkpoint() {
        use rove_foundation::types::PromptCompactionState;
        use rove_state::task_state::PromptCheckpoint;

        let run_id = RunId::new();
        let report = make_report("claude-sonnet-4-5", 100, 20, 0);
        let state = TaskState {
            schema_version: 1,
            session_id: report.session_id,
            job_id: report.job_id,
            run_id,
            goal: "test".to_string(),
            step: 2,
            history: Vec::new(),
            summary: Some("summary".to_string()),
            checkpoint: Some(PromptCheckpoint {
                observed_files: Vec::new(),
                summary: Some("summary".to_string()),
                preserved_tail: Vec::new(),
                session: None,
                plan: None,
                session_memory_pointer: None,
                durable_memory_pointer: None,
                last_step: 2,
                last_event_seq: Some(9),
                token_estimate: 12_345,
                compacted_history_messages: 24,
                compaction: PromptCompactionState {
                    retained_history_messages: None,
                    mode: PromptCompactionMode::ModelGenerated,
                    auto_triggered: true,
                    degraded: false,
                    consecutive_failures: 0,
                    circuit_open: false,
                    next_attempt_after: None,
                    model: Some("claude-sonnet-4-5".to_string()),
                    prompt_version: Some("rove.compaction.v3".to_string()),
                    source_message_count: 30,
                    last_error: None,
                },
                runtime_identity: None,
                agent_profile: None,
                step_ledger: Default::default(),
                execution_lifecycle: Default::default(),
                message_deliveries: Vec::new(),
                history_pruned: false,
            }),
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: Default::default(),
        };
        let snapshot = snapshot_for("claude-sonnet-4-5", run_id, 1);
        let context = context_from_sources(&report, Some(&state), Some(&snapshot))
            .expect("checkpoint context");
        assert_eq!(context.token_estimate, 12_345);
        assert_eq!(context.context_window, Some(200_000));
        assert_eq!(context.compaction_mode.as_deref(), Some("model_generated"));
        assert!(context.compaction_auto_triggered);
        assert_eq!(context.compacted_history_messages, 24);
        assert_eq!(context.compaction_source_messages, 30);
        assert_eq!(
            context.compaction_prompt_version.as_deref(),
            Some("rove.compaction.v3")
        );
    }

    fn aggregate_run(
        model: &str,
        timestamp: &str,
        prompt: u32,
        completion: u32,
        cached: u32,
        cost: Option<CostBreakdown>,
    ) -> UsageAggregateRun {
        UsageAggregateRun {
            timestamp: timestamp.to_string(),
            model: model.to_string(),
            usage: Usage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: prompt + completion,
                cached_tokens: cached,
                cache_creation_tokens: 0,
            },
            cost,
            pricing_meta: Some(("bundled".to_string(), "2026-08-05.1".to_string())),
        }
    }

    fn priced_cost(total_usd: f64) -> Option<CostBreakdown> {
        Some(CostBreakdown {
            currency: "USD".to_string(),
            prompt_usd: total_usd,
            completion_usd: 0.0,
            cache_read_usd: 0.0,
            total_usd,
            availability: PricingAvailability::Priced,
        })
    }

    #[test]
    fn usage_range_parsing_defaults_and_bounds() {
        assert_eq!(parse_usage_range_days(None).unwrap(), 30);
        assert_eq!(parse_usage_range_days(Some("7d")).unwrap(), 7);
        assert_eq!(parse_usage_range_days(Some("400d")).unwrap(), 400);
        assert!(parse_usage_range_days(Some("0d")).is_err());
        assert!(parse_usage_range_days(Some("401d")).is_err());
        assert!(parse_usage_range_days(Some("30")).is_err());
        assert!(parse_usage_range_days(Some("abc")).is_err());
        assert!(parse_usage_range_days(Some("-5d")).is_err());
        assert!(parse_usage_range_days(Some("30x")).is_err());
    }

    #[test]
    fn aggregate_groups_by_day_and_model_within_window() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let end = chrono::NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let runs = vec![
            aggregate_run(
                "claude-sonnet-4-5",
                "2026-11-20T10:00:00Z",
                100,
                50,
                10,
                priced_cost(0.01),
            ),
            aggregate_run(
                "claude-haiku-4-5",
                "2026-11-20T23:30:00Z",
                200,
                100,
                0,
                priced_cost(0.02),
            ),
            aggregate_run(
                "claude-sonnet-4-5",
                "2026-11-22T08:00:00Z",
                300,
                150,
                20,
                priced_cost(0.03),
            ),
            // Outside the window: excluded from every series and total.
            aggregate_run(
                "claude-sonnet-4-5",
                "2026-11-10T00:00:00Z",
                9_999,
                9_999,
                0,
                priced_cost(9.99),
            ),
        ];
        let response = aggregate_usage_runs(runs, start, end, 3, Vec::new());
        assert_eq!(response.range_days, 3);
        assert_eq!(response.start_date, "2026-11-20");
        assert_eq!(response.end_date, "2026-11-22");
        assert_eq!(response.days.len(), 3);
        assert_eq!(response.runs_counted, 3);
        // Empty middle day still serializes so the heatmap never invents gaps.
        assert_eq!(response.days[1].date, "2026-11-21");
        assert_eq!(response.days[1].total_tokens, 0);
        assert_eq!(response.days[0].prompt_tokens, 300);
        assert_eq!(response.days[0].total_tokens, 450);
        assert_eq!(response.days[2].prompt_tokens, 300);
        // Models sorted by total_tokens descending.
        assert_eq!(response.models.len(), 2);
        assert_eq!(response.models[0].model, "claude-sonnet-4-5");
        assert_eq!(response.models[0].total_tokens, 600);
        assert_eq!(response.models[0].cost_usd, Some(0.04));
        assert_eq!(response.models[1].model, "claude-haiku-4-5");
        assert_eq!(response.models[1].cost_usd, Some(0.02));
        assert_eq!(response.totals.total_tokens, 900);
        let cost = response.totals_cost.expect("priced envelope");
        assert_eq!(cost.availability, ProductPricingAvailability::Priced);
        assert_eq!(cost.total_usd, Some(0.06));
        assert_eq!(cost.pricing_source.as_deref(), Some("bundled"));
    }

    #[test]
    fn aggregate_unpriced_run_keeps_tokens_but_cost_unavailable() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let runs = vec![
            aggregate_run(
                "claude-sonnet-4-5",
                "2026-11-22T00:00:00Z",
                100,
                50,
                0,
                priced_cost(0.01),
            ),
            aggregate_run("mystery-x", "2026-11-22T01:00:00Z", 100, 50, 0, None),
        ];
        let response = aggregate_usage_runs(runs, start, start, 1, Vec::new());
        assert_eq!(response.totals.total_tokens, 300);
        let cost = response.totals_cost.expect("envelope");
        assert_eq!(cost.availability, ProductPricingAvailability::Unpriced);
        assert!(cost.total_usd.is_none());
        // The priced model still reports its own sum under the unpriced
        // envelope so the breakdown is not silently zeroed.
        assert_eq!(response.models[0].cost_usd, Some(0.01));
        assert!(response.models[1].cost_usd.is_none());
    }

    #[test]
    fn aggregate_bad_timestamp_is_partial_not_counted() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let runs = vec![
            aggregate_run(
                "claude-sonnet-4-5",
                "not-a-timestamp",
                100,
                50,
                0,
                priced_cost(0.01),
            ),
            aggregate_run(
                "claude-haiku-4-5",
                "2026-11-22T00:00:00Z",
                10,
                5,
                0,
                priced_cost(0.001),
            ),
        ];
        let response = aggregate_usage_runs(runs, start, start, 1, Vec::new());
        assert_eq!(response.runs_counted, 1);
        assert_eq!(response.totals.total_tokens, 15);
        assert_eq!(response.partial_reasons.len(), 1);
        // The counted run stayed priced: exclusion is not a missing price.
        let cost = response.totals_cost.expect("envelope");
        assert_eq!(cost.availability, ProductPricingAvailability::Priced);
    }

    #[test]
    fn aggregate_local_zero_sums_to_zero_not_unpriced() {
        let start = chrono::NaiveDate::from_ymd_opt(2026, 11, 22).unwrap();
        let zero = Some(CostBreakdown {
            currency: "USD".to_string(),
            prompt_usd: 0.0,
            completion_usd: 0.0,
            cache_read_usd: 0.0,
            total_usd: 0.0,
            availability: PricingAvailability::LocalZero,
        });
        let runs = vec![aggregate_run(
            "fake-raw",
            "2026-11-22T00:00:00Z",
            100,
            50,
            0,
            zero,
        )];
        let response = aggregate_usage_runs(runs, start, start, 1, Vec::new());
        let cost = response.totals_cost.expect("local zero");
        assert_eq!(cost.availability, ProductPricingAvailability::LocalZero);
        assert_eq!(cost.total_usd, Some(0.0));
        assert_eq!(response.models[0].cost_usd, Some(0.0));
    }
}
