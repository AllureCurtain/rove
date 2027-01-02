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

#[test]
fn plan_mode_updated_projects_notices_without_breaking_streaming_rows() {
    let mut chat = Conversation::parse("workspace", "session", &page(1, vec![start()])).unwrap();
    assert_eq!(
        chat.event(2, &json!({"type":"llm_chunk","delta":"先看"}).to_string()),
        Some("chunk")
    );
    assert!(chat.streaming_row(1));
    assert_eq!(
        chat.event(
            3,
            &json!({"type":"plan_mode_updated","state":{"active":true}}).to_string()
        ),
        Some("message")
    );
    assert!(chat.turns[0].plan_mode);
    // Repeated active updates while already in plan mode do not duplicate notices.
    assert_eq!(
        chat.event(
            4,
            &json!({"type":"plan_mode_updated","state":{"active":true,"submitted":true}})
                .to_string()
        ),
        Some("continue")
    );
    assert_eq!(
        chat.event(5, &json!({"type":"llm_chunk","delta":"一下"}).to_string()),
        Some("chunk")
    );
    assert_eq!(
        chat.event(
            6,
            &json!({
                "type":"llm_message",
                "full":"先看一下仓库",
                "aborted":false,
                "usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}
            })
            .to_string()
        ),
        Some("message")
    );
    assert_eq!(
        chat.event(
            7,
            &json!({"type":"plan_mode_updated","state":{"active":false,"approved_policy":"auto"}})
                .to_string()
        ),
        Some("message")
    );
    assert!(!chat.turns[0].plan_mode);
    let rows: Vec<_> = chat.rows().collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].text, "你好");
    assert!(rows[1].text.contains("进入计划模式"));
    assert_eq!(rows[2].text, "先看一下仓库");
    assert!(rows[3].text.contains("退出计划模式"));
}

#[test]
fn plan_approval_resolved_only_marks_rejected_for_reject_or_legacy_null() {
    let run_status = |resolved: Value, reason: &str| {
        let mut chat =
            Conversation::parse("workspace", "session", &page(1, vec![start()])).unwrap();
        assert_eq!(chat.event(2, &resolved.to_string()), Some("continue"));
        assert_eq!(
            chat.event(
                3,
                &json!({"type":"run_completed","reason":reason}).to_string()
            ),
            Some("refresh")
        );
        chat.turns[0].status
    };

    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a1","action":"revise","approved_policy":null}),
            "error"
        ),
        "任务出错"
    );
    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a1","action":"revise","approved_policy":null}),
            "final"
        ),
        "已完成"
    );
    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a2","action":"end_discussion","approved_policy":null}),
            "error"
        ),
        "任务出错"
    );
    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a2","action":"end_discussion","approved_policy":null}),
            "final"
        ),
        "已完成"
    );
    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a3","action":"reject","approved_policy":null}),
            "error"
        ),
        "计划未获批准，任务已结束"
    );
    assert_eq!(
        run_status(
            json!({"type":"plan_approval_resolved","approval_id":"a4","approved_policy":null}),
            "error"
        ),
        "计划未获批准，任务已结束"
    );
}

#[test]
fn pending_gate_projects_shared_3_action_legacy_and_tool_gates() {
    let mut chat = Conversation::parse("workspace", "session", &page(1, vec![start()])).unwrap();
    let shared_never = json!({
        "job_id":"job","run_id":"run","status":"running","event_count":1,
        "events":[{"seq":1,"event":start()}],
        "pending_approvals":[],
        "pending_plan_approvals":[{
            "approval_id":"p1",
            "plan":{"goal":"只读核查","steps":[{"id":"s1","title":"检查代码","done":false}],"current_step":0},
            "offered_modes":["never"],
            "actions":["approve","revise","end_discussion"]
        }],
        "pending_inputs":[]
    });
    assert_eq!(chat.reconcile(&shared_never.to_string()), Some(1));
    let gate = chat.gate.as_ref().unwrap();
    assert_eq!(gate.route, "plan-approvals");
    assert_eq!(gate.accept, Some("仅允许只读操作"));
    assert_eq!(gate.accept_mode, Some("never"));
    assert_eq!(gate.offered_modes.len(), 1);
    assert!(gate.revise);
    assert!(gate.end_discussion);
    assert!(!gate.reject);

    let shared_multi = json!({
        "job_id":"job","run_id":"run","status":"running","event_count":1,
        "events":[{"seq":1,"event":start()}],
        "pending_approvals":[],
        "pending_plan_approvals":[{
            "approval_id":"p2",
            "plan":{"goal":"修改实现","steps":[{"id":"s1","title":"编辑文件","done":false}],"current_step":0},
            "offered_modes":["auto","ask","never"],
            "actions":["approve","revise","end_discussion"]
        }],
        "pending_inputs":[]
    });
    assert_eq!(chat.reconcile(&shared_multi.to_string()), Some(1));
    let gate = chat.gate.as_ref().unwrap();
    assert_eq!(gate.accept, Some("自动执行"));
    assert_eq!(gate.accept_mode, Some("auto"));
    assert_eq!(
        gate.offered_modes
            .iter()
            .map(|item| item.mode)
            .collect::<Vec<_>>(),
        vec!["auto", "ask", "never"]
    );

    let legacy = json!({
        "job_id":"job","run_id":"run","status":"running","event_count":1,
        "events":[{"seq":1,"event":start()}],
        "pending_approvals":[],
        "pending_plan_approvals":[{
            "approval_id":"p3",
            "plan":{"goal":"旧门禁","steps":[],"current_step":0},
            "offered_modes":["ask","auto"]
        }],
        "pending_inputs":[]
    });
    assert_eq!(chat.reconcile(&legacy.to_string()), Some(1));
    let gate = chat.gate.as_ref().unwrap();
    assert_eq!(gate.accept, Some("按需询问并执行"));
    assert_eq!(gate.accept_mode, Some("ask"));
    assert!(!gate.revise);
    assert!(!gate.end_discussion);
    assert!(gate.reject);

    let tool = json!({
        "job_id":"job","run_id":"run","status":"running","event_count":1,
        "events":[{"seq":1,"event":start()}],
        "pending_approvals":[{"call_id":"c1","name":"write_file","args":{"path":"a.txt"},"reason":"写入"}],
        "pending_inputs":[]
    });
    assert_eq!(chat.reconcile(&tool.to_string()), Some(1));
    let gate = chat.gate.as_ref().unwrap();
    assert_eq!(gate.route, "approvals");
    assert_eq!(gate.accept, Some("允许一次"));
    assert_eq!(gate.accept_mode, None);
    assert!(gate.offered_modes.is_empty());
    assert!(!gate.revise);
    assert!(!gate.end_discussion);
    assert!(gate.reject);
}
