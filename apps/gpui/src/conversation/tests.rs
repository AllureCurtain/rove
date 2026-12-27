use serde_json::{Value, json};

use super::Conversation;

fn start() -> Value {
    json!({"type":"run_started", "job_id":"job", "run_id":"run", "user_message":"你好"})
}

fn page(ordinal: u64, events: Vec<Value>) -> String {
    let count = events.len();
    let items: Vec<_> = events
        .into_iter()
        .enumerate()
        .map(|(index, event)| json!({"seq":index+1, "event":event}))
        .collect();
    json!({
        "workspace_id":"workspace", "product_session_id":"session", "status":"complete",
        "partial_reasons":[], "next_before_ordinal":(ordinal > 1).then_some(ordinal),
        "segments":[{
            "binding": {"ordinal":ordinal, "bound_at":"now", "product_session_id":"session",
                "runtime_job_id":"job", "runtime_run_id":"run", "runtime_session_id":"runtime"},
            "run_status":"running", "last_event_seq":count, "observed_through_seq":count,
            "events":items
        }]
    })
    .to_string()
}

#[test]
fn delegated_approval_refreshes_the_parent_snapshot_and_only_its_own_completion_clears_it() {
    let mut chat = Conversation::parse("workspace", "session", &page(1, vec![start()])).unwrap();
    let child =
        |event: Value| json!({"type":"subagent_event","parent_call_id":"delegate","event":event});
    let request = child(
        json!({"type":"tool_call_approval_needed", "call_id":"child", "name":"write_file", "args":{}, "reason":"request"}),
    );
    assert_eq!(chat.event(2, &request.to_string()), Some("state"));
    assert!(chat.gate.is_none());
    let mut state = json!({
        "job_id":"other-job", "run_id":"run", "status":"running", "event_count":2,
        "events":[{"seq":1,"event":start()},{"seq":2,"event":request}],
        "pending_approvals":[{"call_id":"child","name":"write_file", "args":{}, "reason":"snapshot"}],
        "pending_inputs":[]
    });
    assert_eq!(chat.reconcile(&state.to_string()), None);
    assert!(chat.gate.is_none());
    state["job_id"] = json!("job");
    assert_eq!(chat.reconcile(&state.to_string()), Some(2));
    let gate = chat.gate.as_ref().unwrap();
    assert_eq!(gate.id, "child");
    assert!(gate.details.contains("snapshot"));
    let complete = |id: &str| json!({"type":"tool_call_completed", "call_id":id, "result":{"call_id":id,"output":"ok"}});
    assert_eq!(
        chat.event(3, &complete("other").to_string()),
        Some("continue")
    );
    assert!(chat.gate.is_some());
    assert_eq!(
        chat.event(4, &child(complete("child")).to_string()),
        Some("state")
    );
    assert!(chat.gate.is_none());
    let terminal =
        child(json!({"type":"run_completed", "reason":"final", "output":"delegate reply"}));
    assert_eq!(chat.event(5, &terminal.to_string()), Some("continue"));
    assert_eq!(chat.live().unwrap().cursor, 5);
    assert_eq!(chat.rows().count(), 1);
}

#[test]
fn replay_preserves_prepended_history_and_rejects_stale_or_malformed_pages() {
    let latest = page(2, vec![start()]);
    let mut chat = Conversation::parse("workspace", "session", &latest).unwrap();
    let mut stream = vec![start()];
    stream.extend((0..10_000).map(|_| json!({"type":"llm_chunk", "delta":"汉字"})));
    let refresh = Conversation::parse("workspace", "session", &page(2, stream)).unwrap();
    let older = page(
        1,
        vec![start(), json!({"type":"run_completed", "reason":"final"})],
    );
    chat.restore("workspace", "session", &older, true).unwrap();
    chat.merge(refresh, false).unwrap();
    assert_eq!(chat.before, None);
    assert!(chat.restore("workspace", "session", &older, true).is_none());
    assert!(chat.restore("wrong", "session", &latest, false).is_none());
    assert!(chat.restore("workspace", "session", "{", false).is_none());
    assert_eq!(chat.turns.len(), 2);
    assert_eq!(chat.rows().last().unwrap().text, "汉字".repeat(10_000));
    let delivery = json!({"type":"message_applied_current_run", "id":"mine"}).to_string();
    assert_eq!(chat.event(10_003, &delivery), None);
    assert!(!chat.claimed("mine"));
    assert_eq!(chat.event(10_002, &delivery), Some("continue"));
    assert!(chat.claimed("mine"));
}
