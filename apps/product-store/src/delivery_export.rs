//! Deterministic, self-contained local delivery reports.

use rove_foundation::{secret_patterns, secrets};
use serde_json::Value;

use crate::ProductStoreError;
use crate::canvas_export::{REPORT_HEAD, REPORT_THEME_CSS};
use crate::delivery::{
    DeliveryAttempt, DeliveryBatchExport, DeliveryBatchItem, DeliveryItemStatus, DeliveryPreview,
};

const DELIVERY_CSS: &str = r#"
* { box-sizing: border-box; }
body {
    width: min(1120px, calc(100% - 32px));
    margin: auto;
    color: var(--ink);
    background: var(--bg);
    font: 16px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    overflow-wrap: anywhere;
}
header { padding: 36px 0 24px; }
h1, h2, h3 { margin: 0; line-height: 1.25; }
h1 { font-size: clamp(1.75rem, 4vw, 2.75rem); letter-spacing: -.03em; }
h2 { font-size: 1.25rem; }
h3 { margin-top: 1.25rem; font-size: 1rem; }
p, pre, dl { margin: 12px 0 0; }
.meta, dt, footer { color: var(--muted); font-size: .875rem; }
header > .meta:first-child { margin: 0 0 6px; font-weight: 600; }
main { display: grid; gap: 20px; }
section {
    min-width: 0;
    padding: clamp(16px, 3vw, 24px);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: var(--shadow);
}
details { margin-top: 12px; border-top: 1px solid var(--border); }
details details { padding-inline-start: 16px; }
summary { cursor: pointer; padding: 10px 0 2px; font-weight: 600; }
summary:hover { text-decoration: underline; }
summary:focus-visible { outline: 2px solid var(--ink); outline-offset: 3px; }
dl { display: grid; grid-template-columns: 10rem minmax(0, 1fr); gap: 6px 16px; }
dd { margin: 0; }
code, pre, dd { font: .875rem/1.55 ui-monospace, SFMono-Regular, Consolas, monospace; }
pre {
    max-height: 34rem;
    overflow: auto;
    white-space: pre-wrap;
    padding: 12px;
    background: var(--surface-alt);
    border-radius: 8px;
}
.failure { color: var(--negative); }
footer { padding: 24px 0 36px; }
@media (max-width: 480px) {
    dl { grid-template-columns: 1fr; gap: 2px; }
    dt { margin-top: 8px; }
}
@media print {
    body { width: 100%; }
    section { box-shadow: none; }
    pre { max-height: none; overflow: visible; }
}
"#;

fn escape(value: &str) -> String {
    secret_patterns::redact_secret_patterns(secrets::registry().redact_text(value))
        .0
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn status_counts(items: &[DeliveryBatchItem]) -> String {
    let mut counts = std::collections::BTreeMap::<&'static str, usize>::new();
    for item in items {
        *counts.entry(item.status.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(status, count)| format!("{status}: {count}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn attempt_html(attempt: &DeliveryAttempt) -> String {
    let mut html = String::new();
    html.push_str(&format!(
        "<details><summary>Attempt {} · {} · session {}</summary>",
        attempt.attempt_no,
        escape(attempt.status.as_str()),
        escape(&attempt.product_session_id)
    ));
    html.push_str("<dl>");
    html.push_str(&format!(
        "<dt>Attempt ID</dt><dd>{}</dd><dt>Run / Job</dt><dd>{} / {}</dd>",
        escape(&attempt.id),
        escape(attempt.run_id.as_deref().unwrap_or("not bound")),
        escape(attempt.job_id.as_deref().unwrap_or("not bound")),
    ));
    html.push_str(&format!(
        "<dt>Plan revision</dt><dd>{}</dd><dt>Snapshot</dt><dd>{}</dd>",
        attempt.plan_snapshot.plan.revision,
        escape(&attempt.plan_snapshot.snapshot_digest)
    ));
    if let Some(completed) = &attempt.agent_completed_at {
        html.push_str(&format!(
            "<dt>Agent completed</dt><dd>{}</dd>",
            escape(completed)
        ));
    }
    if let Some(commit) = &attempt.delivered_commit {
        html.push_str(&format!(
            "<dt>Delivered commit</dt><dd>{}</dd>",
            escape(commit)
        ));
    }
    if let Some(error) = &attempt.error_message {
        html.push_str(&format!(
            "<dt>Error</dt><dd class=failure>{}</dd>",
            escape(error)
        ));
    }
    html.push_str("</dl>");
    if !attempt.plan_snapshot.resolved_skills.is_empty() {
        html.push_str("<h3>Frozen skills</h3>");
        for skill in &attempt.plan_snapshot.resolved_skills {
            html.push_str(&format!(
                "<details><summary>{} · {} · {}</summary><pre>{}</pre></details>",
                escape(&skill.skill_ref),
                escape(&skill.version),
                escape(&skill.content_hash),
                escape(&skill.body)
            ));
        }
    }
    if let Some(validation) = &attempt.validation {
        html.push_str(&format!(
            "<h3>Disk acceptance · {}</h3>",
            escape(validation.status.as_str())
        ));
        if !validation.failure_reasons.is_empty() {
            html.push_str(&format!(
                "<pre class=failure>{}</pre>",
                escape(&validation.failure_reasons.join("\n"))
            ));
        }
        for artifact in &validation.artifacts {
            html.push_str(&format!(
                "<details><summary>Artifact {} · {} bytes · {}</summary>",
                escape(&artifact.path),
                artifact.byte_length,
                escape(artifact.sha256.as_deref().unwrap_or("no hash"))
            ));
            if !artifact.failure_reasons.is_empty() {
                html.push_str(&format!(
                    "<pre class=failure>{}</pre>",
                    escape(&artifact.failure_reasons.join("\n"))
                ));
            }
            if let Some(content) = &artifact.content {
                html.push_str(&format!("<pre>{}</pre>", escape(content)));
            }
            if artifact.content_truncated {
                html.push_str("<p class=meta>Artifact content truncated.</p>");
            }
            html.push_str("</details>");
        }
        for check in &validation.checks {
            html.push_str(&format!(
                "<details><summary>Check {} · exit {} · {} ms</summary>",
                escape(&check.command),
                check
                    .exit_code
                    .map_or_else(|| "unknown".into(), |code| code.to_string()),
                check.duration_ms,
            ));
            if let Some(reason) = &check.failure_reason {
                html.push_str(&format!("<pre class=failure>{}</pre>", escape(reason)));
            }
            for (label, output) in [("stdout", &check.stdout), ("stderr", &check.stderr)] {
                if !output.is_empty() {
                    html.push_str(&format!(
                        "<p class=meta>{label}</p><pre>{}</pre>",
                        escape(output)
                    ));
                }
            }
            if check.truncated {
                html.push_str("<p class=meta>Check output truncated.</p>");
            }
            html.push_str("</details>");
        }
    }
    html.push_str("</details>");
    html
}

fn preview_html(preview: &DeliveryPreview) -> String {
    format!(
        "<details><summary>Preview {} · {} files · target {}</summary><p>Fingerprint: <code>{}</code></p><pre>{}</pre></details>",
        escape(&preview.id),
        preview.files.len(),
        escape(&preview.target_commit),
        escape(&preview.fingerprint),
        if preview.diff.is_empty() {
            "No changes.".into()
        } else {
            escape(&preview.diff)
        }
    )
}

pub fn render_delivery_batch_html(export: &DeliveryBatchExport) -> String {
    let batch = &export.batch;
    let mut html = String::from(REPORT_HEAD);
    html.push_str(&format!(
        "<title>ROVE {} · {}</title><style>",
        escape(&batch.snapshot.plan.name),
        escape(&batch.id)
    ));
    html.push_str(REPORT_THEME_CSS);
    html.push_str(DELIVERY_CSS);
    html.push_str("</style></head><body>");
    html.push_str(&format!(
        "<header><p class=meta>ROVE local delivery report</p><h1>{}</h1>\
         <p class=meta>Plan revision {} · Batch <code>{}</code></p>\
         <p><strong>{}</strong> · Concurrency {} · {} rollout</p>\
         <p>{}</p><p class=meta>Generated {} · Schema {} · Snapshot <code>{}</code></p></header>",
        escape(&batch.snapshot.plan.name),
        batch.plan_revision,
        escape(&batch.id),
        escape(batch.status.as_str()),
        batch.concurrency_limit,
        escape(batch.rollout_policy.as_str()),
        escape(&status_counts(&batch.items)),
        escape(&export.generated_at),
        export.schema_version,
        escape(&batch.snapshot.snapshot_digest),
    ));
    html.push_str(
        "<main><section><h2>Acceptance criteria</h2>\
         <p>After the agent finishes, ROVE checks the files on disk. Review the results before \
         approving a merge. The delivered commit confirms delivery to the target branch. \
         A missing result means ROVE has no recorded evidence for that step.</p></section>",
    );
    html.push_str(&format!(
        "<section><h2>Frozen plan</h2><pre>{}</pre>",
        escape(&batch.snapshot.plan.task)
    ));
    let checks = &batch.snapshot.plan.checks;
    if !checks.is_empty() {
        let commands = checks
            .iter()
            .map(|check| check.command.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        html.push_str(&format!("<h3>Checks</h3><pre>{}</pre>", escape(&commands)));
    }
    html.push_str("</section>");
    for item in &batch.items {
        html.push_str(&format!(
            "<section><h2>{} · {}</h2>\
             <p><strong>{}</strong>{} · Target branch <code>{}</code></p>\
             <p class=meta>Item {} · Workspace {}</p>",
            escape(&item.workspace_name),
            escape(item.group.as_str()),
            escape(item.status.as_str()),
            if item.status == DeliveryItemStatus::NoChange {
                " · Already satisfied"
            } else {
                ""
            },
            escape(&item.target_branch),
            escape(&item.id),
            escape(&item.workspace_id),
        ));
        if !item.parameters.is_empty() {
            html.push_str(&format!(
                "<h3>Parameters</h3><pre>{}</pre>",
                escape(&serde_json::to_string_pretty(&item.parameters).unwrap_or_default())
            ));
        }
        for attempt in &item.attempts {
            html.push_str(&attempt_html(attempt));
        }
        if item.attempts.is_empty() {
            html.push_str("<p class=meta>Pending: no attempt has been dispatched.</p>");
        }
        html.push_str("</section>");
    }
    let latest_validation_ids = batch
        .items
        .iter()
        .flat_map(|item| &item.attempts)
        .filter_map(|attempt| attempt.validation.as_ref().map(|report| report.id.as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    html.push_str("<section><h2>Superseded validation evidence</h2>");
    let mut historical = 0;
    for report in &export.validations {
        if latest_validation_ids.contains(report.id.as_str()) {
            continue;
        }
        historical += 1;
        html.push_str(&format!(
            "<details><summary>{} · {} · {}</summary><pre>{}</pre></details>",
            escape(&report.attempt_id),
            escape(report.status.as_str()),
            escape(&report.finished_at),
            escape(&serde_json::to_string_pretty(report).unwrap_or_default())
        ));
    }
    if historical == 0 {
        html.push_str("<p class=meta>No superseded validation reports.</p>");
    }
    html.push_str("</section><section><h2>Worktree provenance and cleanup</h2>");
    for worktree in &export.worktrees {
        html.push_str(&format!(
            "<details><summary>{} · {} · session {}</summary><dl><dt>Origin</dt><dd>{}</dd><dt>Worktree</dt><dd>{}</dd><dt>Base</dt><dd>{}</dd><dt>Delivered</dt><dd>{}</dd><dt>Cleanup</dt><dd>{}</dd></dl></details>",
            escape(&worktree.workspace_name),
            escape(worktree.status.as_str()),
            escape(&worktree.product_session_id),
            escape(&worktree.origin_root),
            escape(&worktree.worktree_path),
            escape(&worktree.base_commit),
            escape(worktree.delivered_commit.as_deref().unwrap_or("not delivered")),
            escape(worktree.cleanup_status.as_deref().unwrap_or("retained")),
        ));
    }
    html.push_str("</section><section><h2>Historical diffs</h2>");
    for preview in &export.previews {
        html.push_str(&preview_html(preview));
    }
    html.push_str("</section></main><footer>Offline delivery report generated by ROVE.</footer></body></html>");
    html
}

fn redact_export_patterns(value: &mut Value) {
    match value {
        Value::String(text) => {
            *text = secret_patterns::redact_secret_patterns(std::mem::take(text)).0;
        }
        Value::Array(items) => items.iter_mut().for_each(redact_export_patterns),
        Value::Object(fields) => {
            for (name, field) in fields {
                if secrets::is_declared_secret_field_name(name)
                    || secrets::is_credential_bearing_header_name(name)
                {
                    *field = Value::String(secrets::DECLARED_SECRET_FIELD_MARKER.to_owned());
                } else {
                    redact_export_patterns(field);
                }
            }
        }
        _ => {}
    }
}

pub fn delivery_batch_json(export: &DeliveryBatchExport) -> Result<Vec<u8>, ProductStoreError> {
    let invalid = |_| crate::delivery::delivery_storage_error("delivery JSON export failed");
    let mut value = serde_json::to_value(export).map_err(invalid)?;
    secrets::registry().redact_json_value(&mut value);
    redact_export_patterns(&mut value);
    serde_json::to_vec_pretty(&value).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_escapes_artifact_content_and_requires_no_external_assets() {
        let mut export: DeliveryBatchExport = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-01-01T00:00:00Z",
            "batch": {
                "id": "batch-1", "plan_id": "plan-1", "plan_revision": 1,
                "snapshot": {"plan": {"id":"plan-1","name":"Upgrade <script>","task":"keep & verify","skill_refs":[],"artifacts":[],"checks":[],"repositories":[],"revision":1,"created_at":"now","updated_at":"now"},"resolved_skills":[],"snapshot_digest":"digest"},
                "concurrency_limit": 2, "rollout_policy": "manual", "rollout_released": false,
                "status": "completed", "items": [], "idempotency_key": "key", "created_at": "now", "updated_at": "now"
            },
            "worktrees": [], "previews": []
        })).unwrap();
        let html = render_delivery_batch_html(&export);
        assert!(html.contains("<html lang=\"en\">"));
        assert!(html.contains("Content-Security-Policy"));
        assert!(html.contains("default-src 'none'; script-src 'none'"));
        assert!(html.contains("prefers-color-scheme:dark"));
        assert!(html.contains("Upgrade &lt;script&gt;"));
        assert!(html.contains("keep &amp; verify"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        export.batch.snapshot.plan.task = format!("Bearer {}", "synthetic-example");
        let html = render_delivery_batch_html(&export);
        let json: Value = serde_json::from_slice(&delivery_batch_json(&export).unwrap()).unwrap();
        assert!(!html.contains("synthetic-example"));
        assert_eq!(
            json["batch"]["snapshot"]["plan"]["task"],
            secret_patterns::SECRET_PATTERN_MARKER
        );
    }
}
