//! Exercise the native transport against the real embedded API and offline Engine.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use rove_api::ApiOwnershipError;
use serde_json::json;
use tokio::time;

use super::api::Api;
use super::server::Server;
use crate::conversation::{Conversation, Role};

#[test]
fn embedded_fake_session() {
    // Configuration and trust discovery are process-global. Give the test its
    // own process so other tests can run in parallel without sharing overrides.
    const CHILD: &str = "ROVE_GPUI_TEST_CHILD";
    if let Some(root) = env::var_os(CHILD).map(PathBuf::from) {
        assert_eq!(env::current_dir().unwrap(), root.join("workspace"));
        assert_eq!(env::var_os("ROVE_DESKTOP_ROOT").unwrap(), root.as_os_str());
        assert_eq!(env::var("ROVE_MODEL").unwrap(), "fake");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            time::timeout(Duration::from_secs(45), exercise_session())
                .await
                .expect("embedded session must finish within 45 seconds");
        });
        exercise_window(&runtime);
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    // This end-to-end test pauses turns at the legacy plan gate so it can
    // exercise approval, rejection, cancellation, and multi-client queueing
    // against `ROVE_MODEL=fake`. Opt into `plan_react` explicitly now that new
    // runs default to the shared React loop; shared-loop Plan Mode is covered
    // separately by `shared_plan_gate_actions_feedback_and_slash_plan_in_desktop_window`.
    let config_root = root.join("config");
    fs::create_dir_all(&config_root).unwrap();
    fs::write(
        config_root.join("config.toml"),
        "schema_version = 1\n[runtime.execution]\nstrategy = \"plan_react\"\n",
    )
    .unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .current_dir(&workspace)
        .env_clear()
        .env(CHILD, &root)
        .env("ROVE_MODEL", "fake")
        .env("ROVE_PROVIDER", "fake")
        .env("ROVE_HOME", &root)
        .env("ROVE_DESKTOP_ROOT", &root)
        .env("ROVE_CONFIG_ROOT", root.join("config"))
        .env("ROVE_PROJECT_TRUST_STORE", root.join("trust.sqlite"));
    for key in ["PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = env::var_os(key) {
            child.env(key, value);
        }
    }
    assert!(child.status().unwrap().success());
    assert!(root.join("state/product.sqlite").is_file());
}

async fn exercise_session() {
    let server = Server::start().await.unwrap();
    assert!(server.addr.ip().is_loopback());
    let duplicate = Server::start()
        .await
        .err()
        .expect("exclusive host ownership");
    assert!(matches!(
        duplicate.downcast_ref::<ApiOwnershipError>(),
        Some(ApiOwnershipError::Busy)
    ));
    let unauthenticated = Api::new(server.addr, "invalid".into()).unwrap();
    assert!(unauthenticated.workspaces().await.is_err());
    let api = Api::new(server.addr, server.token.clone()).unwrap();
    exercise_input(&server, &api).await;
    exercise_tool_rejection_feedback(&server, &api).await;
    let folder = env::current_dir().unwrap();
    let workspace = api
        .create_workspace(folder.to_str().unwrap())
        .await
        .unwrap()
        .id;
    let session = api.create_session(&workspace).await.unwrap().id;
    let prompt = "整理今天的笔记";
    let id = api.send(&session, prompt, "first", &[]).await.unwrap();
    assert_eq!(api.send(&session, prompt, "first", &[]).await.unwrap(), id);
    let mut chat = pending_plan(&api, &workspace, &session).await;
    let message = api.message(&session, &id).await.unwrap();
    assert_eq!(message.content, prompt);
    assert_eq!(
        message.successor_run_id.flatten().unwrap(),
        chat.live().unwrap().run
    );
    let mut unrelated = id.clone();
    unrelated.id = workspace.clone();
    assert!(api.message(&session, &unrelated).await.is_err());
    assert_eq!(chat.turns.len(), 1);
    let live = chat.live().unwrap();
    let gate = chat.gate.as_ref().unwrap();
    let mut events = api.events(&live.job, live.cursor).await.unwrap();
    api.decide_plan(&live.job, &gate.id, "approve", gate.accept_mode, None)
        .await
        .unwrap();
    let mut chunks = 0;
    loop {
        let (seq, data) = events.next().await.unwrap();
        match chat.event(seq, &data).unwrap() {
            "chunk" => chunks += 1,
            "refresh" => break,
            _ => {}
        }
    }
    drop(events);
    assert!(chunks > 0);
    assert!(chat.live().is_none());
    assert_eq!(chat.turns[0].status, "已完成");
    assert_eq!(
        chat.rows().last().unwrap().text,
        format!("fake response: {prompt}")
    );

    let file = folder.join("笔记.txt");
    fs::write(&file, "").unwrap();
    assert!(api.upload(&session, &file).await.is_err());
    fs::write(&file, "今日会议纪要").unwrap();
    #[cfg(unix)]
    {
        let linked = folder.join("linked.txt");
        std::os::unix::fs::symlink(&file, &linked).unwrap();
        assert!(api.upload(&session, &linked).await.is_err());
        let fifo = folder.join("pipe.txt");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            time::timeout(Duration::from_secs(2), api.upload(&session, &fifo))
                .await
                .unwrap()
                .is_err()
        );
    }
    let attachment = api.upload(&session, &file).await.unwrap();
    assert_eq!(attachment.name, "笔记.txt");
    api.send(&session, "核对附件", "second", &[attachment])
        .await
        .unwrap();
    let second = pending_plan(&api, &workspace, &session).await;
    let gate = second.gate.as_ref().unwrap();
    let job = &second.live().unwrap().job;
    api.decide_plan(job, &gate.id, "reject", None, None)
        .await
        .unwrap();
    let rejected = finished_history(&api, &workspace, &session, 2).await;
    assert_eq!(rejected.turns[1].status, "计划未获批准，任务已结束");

    let separate = api.create_session(&workspace).await.unwrap().id;
    api.send(&separate, "停止这次任务", "third", &[])
        .await
        .unwrap();
    let third = pending_plan(&api, &workspace, &separate).await;
    api.cancel(&third.live().unwrap().job).await.unwrap();
    let stopped = finished_history(&api, &workspace, &separate, 1).await;
    // Cancellation also rejects outstanding plan requests. Either signal can
    // reach the Engine first, but neither permits the plan to execute.
    assert!(matches!(
        stopped.turns[0].status,
        "已停止" | "计划未获批准，任务已结束"
    ));

    let slash_plan = api.create_session(&workspace).await.unwrap().id;
    let slash_receipt = api
        .send(&slash_plan, "/plan 检查项目结构", "slash-plan", &[])
        .await
        .unwrap();
    let slash_message = api.message(&slash_plan, &slash_receipt).await.unwrap();
    assert_eq!(slash_message.content, "/plan 检查项目结构");
    let slash_pending = pending_plan(&api, &workspace, &slash_plan).await;
    let slash_gate = slash_pending.gate.as_ref().unwrap();
    api.decide_plan(
        &slash_pending.live().unwrap().job,
        &slash_gate.id,
        "approve",
        slash_gate.accept_mode,
        None,
    )
    .await
    .unwrap();
    let slash_finished = finished_history(&api, &workspace, &slash_plan, 1).await;
    assert_eq!(slash_finished.turns[0].status, "已完成");
    assert!(
        slash_finished
            .rows()
            .any(|row| row.role == Role::Assistant
                && row.text == "fake response: /plan 检查项目结构")
    );
    // A rejected plan may have a deterministic finalization summary. Only
    // the approved turn may have generated an actual Fake reply.
    assert_eq!(
        rejected
            .rows()
            .filter(|row| row.role == Role::Assistant && row.text.starts_with("fake response: "))
            .count(),
        1
    );
    server.shutdown().await;

    let restarted = restart().await;
    let api = Api::new(restarted.addr, restarted.token.clone()).unwrap();
    assert_eq!(api.workspaces().await.unwrap()[0].id, workspace);
    assert!(
        api.sessions(&workspace)
            .await
            .unwrap()
            .iter()
            .any(|s| s.id == session)
    );
    let restored = history(&api, &workspace, &session).await;
    assert!(restored.partial.is_empty());
    assert!(restored.live().is_none());
    assert!(restored.rows().eq(rejected.rows()));
    restarted.shutdown().await;
}

// Request an actual input gate without configuring a provider or changing the
// product session defaults used by the window test.
async fn exercise_input(server: &Server, api: &Api) {
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(format!("http://{}/jobs", server.addr))
        .bearer_auth(&server.token)
        .json(&json!({
            "model":"fake-raw", "max_steps":1,
            "message":json!({"tool":"request_input", "args":{"prompt":"继续吗？"}}).to_string()
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    let job = response["job_id"].as_str().unwrap();
    let mut answered = false;
    loop {
        let state: crate::generated::JobStateResponse =
            serde_json::from_str(&api.state(job).await.unwrap()).unwrap();
        if let Some(input) = state.pending_inputs.first() {
            assert_eq!(input.prompt, "继续吗？");
            api.answer(job, &input.input_id, "请继续").await.unwrap();
            assert!(api.answer(job, &input.input_id, "重复回答").await.is_err());
            answered = true;
        }
        if state.status != "running" {
            assert!(answered);
            assert!(state.events.iter().any(|item| matches!(item.event.as_ref(),
                crate::generated::StreamEvent::LlmMessage {full, ..} if full == "请继续")));
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
}

async fn exercise_tool_rejection_feedback(server: &Server, api: &Api) {
    let target = env::current_dir().unwrap().join("reject-feedback.txt");
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(format!("http://{}/jobs", server.addr))
        .bearer_auth(&server.token)
        .json(&json!({
            "model": "fake-raw",
            "approval": "ask",
            "max_steps": 1,
            "message": json!({"tool": "write_file", "args": {"path": "reject-feedback.txt", "content": "no"}}).to_string()
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    let job = response["job_id"].as_str().unwrap();
    let mut rejected = false;
    loop {
        let state: crate::generated::JobStateResponse =
            serde_json::from_str(&api.state(job).await.unwrap()).unwrap();
        if let Some(tool) = state.pending_approvals.first()
            && !rejected
        {
            api.decide_tool(job, &tool.call_id, false, Some("请改用只读检查"))
                .await
                .unwrap();
            rejected = true;
        }
        if state.status != "running" {
            assert!(rejected);
            assert!(!target.exists());
            let skipped = state.events.iter().any(|item| {
                matches!(
                    item.event.as_ref(),
                    crate::generated::StreamEvent::ToolCallSkipped {
                        status: crate::generated::ToolSkipStatus::Rejected,
                        ..
                    }
                )
            });
            assert!(
                skipped,
                "rejected tool call must emit ToolCallSkipped(Rejected)"
            );
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
}

async fn history(api: &Api, workspace: &str, session: &str) -> Conversation {
    let mut chat = Conversation::default();
    let page = api.transcript(session, None).await.unwrap();
    chat.restore(workspace, session, &page, false).unwrap();
    assert!(chat.gate.is_none(), "history cannot authorize a decision");
    chat
}

async fn pending_plan(api: &Api, workspace: &str, session: &str) -> Conversation {
    loop {
        let mut chat = history(api, workspace, session).await;
        if let Some(live) = chat.live() {
            let state = api.state(&live.job).await.unwrap();
            let snapshot: crate::generated::JobStateResponse =
                serde_json::from_str(&state).unwrap();
            // The transcript writer may publish the next event just before
            // the supervisor advances the in-memory job projection.
            if snapshot.event_count == 0 || snapshot.event_count < live.cursor {
                time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            chat.reconcile(&state).unwrap();
            if let Some(gate) = &chat.gate {
                assert_eq!(gate.route, "plan-approvals");
                assert!(gate.accept.is_some());
                return chat;
            }
        }
        time::sleep(Duration::from_millis(50)).await;
    }
}

async fn finished_history(api: &Api, workspace: &str, session: &str, turns: usize) -> Conversation {
    loop {
        let chat = history(api, workspace, session).await;
        if chat.turns.len() == turns
            && chat.live().is_none()
            && chat
                .turns
                .last()
                .is_some_and(|t| t.status != "请核对运行结果")
        {
            return chat;
        }
        time::sleep(Duration::from_millis(50)).await;
    }
}

// The preview listener can hold its state clone for a final scheduler turn.
async fn restart() -> Server {
    time::timeout(Duration::from_secs(3), async {
        loop {
            match Server::start().await {
                Ok(server) => return server,
                Err(error)
                    if matches!(
                        error.downcast_ref::<ApiOwnershipError>(),
                        Some(ApiOwnershipError::Busy)
                    ) =>
                {
                    time::sleep(Duration::from_millis(25)).await
                }
                Err(error) => panic!("restart failed: {error}"),
            }
        }
    })
    .await
    .expect("previous API host must release its lock")
}

fn exercise_window(runtime: &tokio::runtime::Runtime) {
    use super::shell::Desktop;
    use gpui::{AppContext, TestAppContext, WindowOptions};
    use gpui_kit::test::TestWindowExt;
    let server = runtime.block_on(restart());
    let api = Api::new(server.addr, server.token.clone()).unwrap();
    let mut cx = TestAppContext::single();
    let (handle, view) = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Desktop::new(api.clone(), runtime.handle().clone(), window, cx))
        })
        .unwrap()
    });
    let wait = |cx: &mut TestAppContext, id: &'static str, click: bool| {
        let start = std::time::Instant::now();
        loop {
            cx.run_until_parked();
            let done = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    if window
                        .try_find(id)
                        .is_some_and(|item| item.visible() && item.disabled() != Some(true))
                    {
                        if click {
                            window.click(id, cx);
                        }
                        return true;
                    }
                    false
                })
                .unwrap();
            if done {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {id}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait(&mut cx, "create", true);
    wait(&mut cx, "create", false);
    wait(&mut cx, "attach", false);
    cx.update_window(handle, |_, window, cx| window.input("原生窗口测试", cx))
        .unwrap();
    wait(&mut cx, "send", false);
    // Another client wins the race between the last idle read and our POST.
    // Its approval must remain usable without consuming our queued receipt.
    let session = cx.update(|cx| view.read(cx).current.as_ref().unwrap().read(cx).id.clone());
    let first = runtime
        .block_on(api.send(&session, "先执行的任务", "other-client", &[]))
        .unwrap();
    let workspace = runtime.block_on(api.workspaces()).unwrap().remove(0);
    runtime.block_on(async {
        time::timeout(
            Duration::from_secs(10),
            pending_plan(&api, &workspace.id, &session),
        )
        .await
        .unwrap();
    });
    cx.update_window(handle, |_, window, cx| {
        let current = view.read(cx).current.clone().unwrap();
        current.update(cx, |session, cx| session.send(window, cx));
    })
    .unwrap();
    wait(&mut cx, "approve", false);
    cx.update(|cx| {
        let current = view.read(cx).current.as_ref().unwrap().read(cx);
        assert!(current.chat.live().unwrap().claimed.contains(&first.id));
        assert!(!current.draft.is_empty(), "the second receipt must survive");
    });
    wait(&mut cx, "approve", true);
    wait(&mut cx, "approve", false);
    cx.update(|cx| {
        let current = view.read(cx).current.as_ref().unwrap().read(cx);
        assert_eq!(current.chat.turns.len(), 2);
        assert!(
            current.draft.is_empty(),
            "the second run claimed our message"
        );
    });
    wait(&mut cx, "approve", true);
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        cx.run_until_parked();
        let completed = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let current = view.read(cx).current.as_ref().unwrap().read(cx);
                current.connected
                    && current.chat.live().is_none()
                    && current
                        .chat
                        .rows()
                        .any(|row| row.text == "fake response: 原生窗口测试")
            })
            .unwrap();
        if completed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "approved reply did not appear in the window"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    cx.update(|cx| {
        let current = view.read(cx).current.as_ref().unwrap().read(cx);
        assert_eq!(current.chat.turns.len(), 2);
        assert_eq!(
            current
                .chat
                .rows()
                .filter(|row| row.text == "fake response: 先执行的任务")
                .count(),
            1
        );
    });
    // A run started through the API while the displayed session is idle
    // must make its approval actionable without clicking Send or Refresh.
    let external = runtime
        .block_on(api.send(&session, "由另一个客户端启动", "while-idle", &[]))
        .unwrap();
    wait(&mut cx, "deny", false);
    cx.update(|cx| {
        let current = view.read(cx).current.as_ref().unwrap().read(cx);
        assert!(current.chat.live().unwrap().claimed.contains(&external.id));
    });
    wait(&mut cx, "deny", true);
    wait(&mut cx, "create", false);
    wait(&mut cx, "attach", false);
    // Exercise the gap before the asynchronous create response can be applied.
    cx.update_window(handle, |_, window, cx| {
        window.input("切换会话时保留草稿", cx);
        window.render_frame(cx);
        window.click("create", cx);
        let current = view.read(cx).current.clone().unwrap();
        current.update(cx, |session, cx| {
            assert!(session.navigating);
            assert!(!session.can_send(cx));
            session.send(window, cx);
            session.attach(window, cx);
            assert!(!session.busy());
            assert_eq!(
                session.editor.read(cx).value().as_ref(),
                "切换会话时保留草稿"
            );
        });
    })
    .unwrap();
    wait(&mut cx, "attach", false);
    cx.update(|cx| assert_ne!(view.read(cx).current.as_ref().unwrap().read(cx).id, session));
    cx.quit();
    runtime.block_on(server.shutdown());
}

#[test]
fn shared_plan_gate_actions_feedback_and_slash_plan_in_desktop_window() {
    use super::shell::Desktop;
    use gpui::{AppContext, TestAppContext, WindowOptions};
    use gpui_kit::test::TestWindowExt;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const WS_ID: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8W1";
    const SESS_ID: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8S1";
    const JOB_ID: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8J1";
    const RUN_ID: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8R1";
    const RT_SESS_ID: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8T1";
    const APP_1: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8A1";
    const APP_2: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8A2";
    const APP_3: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8A3";
    const CALL_1: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8C1";
    const MSG_1: &str = "01J8Z0M6Q3W9F2V7B4K1N5T8M1";

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Phase {
        PlanGate1,
        PlanGate2,
        PlanGate3,
        ToolGate,
        Idle,
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let phase = Arc::new(Mutex::new(Phase::PlanGate1));
    let recorded = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
    let (addr, server_task) = runtime.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let phase = Arc::clone(&phase);
        let recorded = Arc::clone(&recorded);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let phase = Arc::clone(&phase);
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let headers = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let mut lines = headers.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("");
                    let path = target.split('?').next().unwrap_or(target).to_string();
                    let content_len = lines
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body_bytes = &buf[header_end..header_end + content_len];

                    let current_phase = *phase.lock().unwrap();
                    let (status, content_type, resp_body) = match (method.as_str(), path.as_str()) {
                        ("GET", "/product/workspaces") => (
                            "200 OK",
                            "application/json",
                            json!({
                                "workspaces": [{
                                    "id": WS_ID,
                                    "canonical_root": "/tmp/rove-test",
                                    "display_name": "测试工作区",
                                    "kind": "folder",
                                    "pinned": false,
                                    "last_opened_at": "2027-01-01T00:00:00Z",
                                    "created_at": "2027-01-01T00:00:00Z",
                                    "updated_at": "2027-01-01T00:00:00Z"
                                }]
                            })
                            .to_string(),
                        ),
                        ("GET", "/product/sessions") => (
                            "200 OK",
                            "application/json",
                            json!({
                                "sessions": [{
                                    "id": SESS_ID,
                                    "workspace_id": WS_ID,
                                    "title": "计划门禁测试",
                                    "status": if current_phase == Phase::Idle { "idle" } else { "running" },
                                    "created_at": "2027-01-01T00:00:00Z",
                                    "updated_at": "2027-01-01T00:00:00Z"
                                }]
                            })
                            .to_string(),
                        ),
                        ("GET", "/product/events") => {
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n: keep-alive\n\n";
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                        ("GET", p) if p == format!("/product/sessions/{SESS_ID}/transcript") => {
                            let mut events = vec![json!({
                                "seq": 1,
                                "event": {"type": "run_started", "job_id": JOB_ID, "run_id": RUN_ID, "user_message": "/plan 检查"}
                            })];
                            let run_status = if current_phase == Phase::Idle {
                                events.push(json!({
                                    "seq": 2,
                                    "event": {"type": "run_completed", "reason": "final", "output": "已完成检查"}
                                }));
                                "done"
                            } else {
                                "running"
                            };
                            let count = events.len();
                            (
                                "200 OK",
                                "application/json",
                                json!({
                                    "workspace_id": WS_ID,
                                    "product_session_id": SESS_ID,
                                    "status": "complete",
                                    "partial_reasons": [],
                                    "segments": [{
                                        "binding": {
                                            "ordinal": 1,
                                            "bound_at": "2027-01-01T00:00:00Z",
                                            "product_session_id": SESS_ID,
                                            "runtime_job_id": JOB_ID,
                                            "runtime_run_id": RUN_ID,
                                            "runtime_session_id": RT_SESS_ID
                                        },
                                        "run_status": run_status,
                                        "last_event_seq": count,
                                        "observed_through_seq": count,
                                        "events": events
                                    }]
                                })
                                .to_string(),
                            )
                        }
                        ("GET", p) if p == format!("/jobs/{JOB_ID}/state") => {
                            let mut pending_plan_approvals = Vec::new();
                            let mut pending_approvals = Vec::new();
                            let mut events = vec![json!({
                                "seq": 1,
                                "event": {"type": "run_started", "job_id": JOB_ID, "run_id": RUN_ID, "user_message": "/plan 检查"}
                            })];
                            let status_str = match current_phase {
                                Phase::PlanGate1 => {
                                    pending_plan_approvals.push(json!({
                                        "approval_id": APP_1,
                                        "plan": {"goal": "方案一", "steps": [{"id": "s1", "title": "检查步骤", "done": false}], "current_step": 0},
                                        "offered_modes": ["ask", "auto", "never"],
                                        "actions": ["approve", "revise", "end_discussion"]
                                    }));
                                    "running"
                                }
                                Phase::PlanGate2 => {
                                    pending_plan_approvals.push(json!({
                                        "approval_id": APP_2,
                                        "plan": {"goal": "方案二", "steps": [{"id": "s1", "title": "细化步骤", "done": false}], "current_step": 0},
                                        "offered_modes": ["never"],
                                        "actions": ["approve", "revise", "end_discussion"]
                                    }));
                                    "running"
                                }
                                Phase::PlanGate3 => {
                                    pending_plan_approvals.push(json!({
                                        "approval_id": APP_3,
                                        "plan": {"goal": "方案三", "steps": [{"id": "s1", "title": "最终执行", "done": false}], "current_step": 0},
                                        "offered_modes": ["auto", "ask", "never"],
                                        "actions": ["approve", "revise", "end_discussion"]
                                    }));
                                    "running"
                                }
                                Phase::ToolGate => {
                                    pending_approvals.push(json!({
                                        "call_id": CALL_1,
                                        "name": "write_file",
                                        "args": {"path": "demo.txt", "content": "hi"},
                                        "reason": "需要写入文件"
                                    }));
                                    "running"
                                }
                                Phase::Idle => {
                                    events.push(json!({
                                        "seq": 2,
                                        "event": {"type": "run_completed", "reason": "final", "output": "已完成检查"}
                                    }));
                                    "done"
                                }
                            };
                            (
                                "200 OK",
                                "application/json",
                                json!({
                                    "job_id": JOB_ID,
                                    "run_id": RUN_ID,
                                    "status": status_str,
                                    "event_count": events.len(),
                                    "events": events,
                                    "pending_approvals": pending_approvals,
                                    "pending_plan_approvals": pending_plan_approvals,
                                    "pending_inputs": []
                                })
                                .to_string(),
                            )
                        }
                        ("GET", p) if p == format!("/jobs/{JOB_ID}/events") => {
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n: keep-alive\n\n";
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.flush().await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                        ("POST", p) if p.starts_with(&format!("/jobs/{JOB_ID}/")) => {
                            let payload: serde_json::Value =
                                serde_json::from_slice(body_bytes).unwrap();
                            recorded
                                .lock()
                                .unwrap()
                                .push((path.to_string(), payload));
                            let mut next = phase.lock().unwrap();
                            *next = match *next {
                                Phase::PlanGate1 => Phase::PlanGate2,
                                Phase::PlanGate2 => Phase::PlanGate3,
                                Phase::PlanGate3 => Phase::ToolGate,
                                Phase::ToolGate | Phase::Idle => Phase::Idle,
                            };
                            ("200 OK", "application/json", "{}".to_string())
                        }
                        ("POST", p) if p == format!("/product/sessions/{SESS_ID}/messages") => {
                            let payload: serde_json::Value =
                                serde_json::from_slice(body_bytes).unwrap();
                            recorded
                                .lock()
                                .unwrap()
                                .push((path.to_string(), payload.clone()));
                            (
                                "201 Created",
                                "application/json",
                                json!({
                                    "id": MSG_1,
                                    "product_session_id": SESS_ID,
                                    "seq": 1,
                                    "role": "user",
                                    "content": payload["content"],
                                    "status": "queued",
                                    "created_at": "2027-01-01T00:00:00Z",
                                    "attachments": []
                                })
                                .to_string(),
                            )
                        }
                        _ => ("404 Not Found", "application/json", "{}".to_string()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(resp_body.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });
        (addr, task)
    });

    let api = Api::new(addr, "test-token".into()).unwrap();
    let mut cx = TestAppContext::single();
    let (handle, view) = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Desktop::new(api.clone(), runtime.handle().clone(), window, cx))
        })
        .unwrap()
    });
    let wait_button = |cx: &mut TestAppContext, id: &'static str| {
        let start = std::time::Instant::now();
        loop {
            cx.run_until_parked();
            let ready = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    window
                        .try_find(id)
                        .is_some_and(|item| item.visible() && item.disabled() != Some(true))
                })
                .unwrap();
            if ready {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "waiting for {id}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let submit_with_feedback =
        |cx: &mut TestAppContext, feedback: &str, button_id: &'static str| {
            wait_button(cx, button_id);
            cx.update_window(handle, |_, window, cx| {
                let current = view.read(cx).current.clone().unwrap();
                current.update(cx, |session, cx| {
                    assert_eq!(session.feedback.read(cx).value().as_ref(), "");
                    session.feedback.update(cx, |input, cx| {
                        input.set_value(feedback.to_string(), window, cx)
                    });
                });
                window.render_frame(cx);
                window.click(button_id, cx);
            })
            .unwrap();
        };

    // Gate 1: shared 3-action plan gate -> click revise with feedback, no legacy deny button.
    wait_button(&mut cx, "revise");
    cx.update_window(handle, |_, window, _| {
        assert!(window.try_find("deny").is_none());
        assert!(window.try_find("end-discussion").is_some());
        assert!(window.try_find("approve").is_some());
        assert!(window.try_find("approve-auto").is_some());
        assert!(window.try_find("approve-never").is_some());
    })
    .unwrap();
    submit_with_feedback(&mut cx, "请拆分第一步", "revise");

    // Gate 2: shared 3-action plan gate -> click end-discussion with feedback.
    submit_with_feedback(&mut cx, "暂时不需要修改", "end-discussion");

    // Gate 3: offered_modes starts with "auto", click primary "approve" with feedback.
    submit_with_feedback(&mut cx, "按最小改动执行", "approve");

    // Gate 4: tool approval gate -> click deny with rejection feedback.
    submit_with_feedback(&mut cx, "不要覆盖该文件", "deny");

    // Idle: type /plan ... into composer and send.
    wait_button(&mut cx, "attach");
    cx.update_window(handle, |_, window, cx| window.input("/plan 整理测试", cx))
        .unwrap();
    wait_button(&mut cx, "send");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("send", cx);
    })
    .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if recorded.lock().unwrap().len() >= 5 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for recorded HTTP requests"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    let requests = recorded.lock().unwrap().clone();
    assert_eq!(
        requests[0],
        (
            format!("/jobs/{JOB_ID}/plan-approvals/{APP_1}"),
            json!({"action": "revise", "feedback": "请拆分第一步"})
        )
    );
    assert_eq!(
        requests[1],
        (
            format!("/jobs/{JOB_ID}/plan-approvals/{APP_2}"),
            json!({"action": "end_discussion", "feedback": "暂时不需要修改"})
        )
    );
    assert_eq!(
        requests[2],
        (
            format!("/jobs/{JOB_ID}/plan-approvals/{APP_3}"),
            json!({"action": "approve", "mode": "auto", "feedback": "按最小改动执行"})
        )
    );
    assert_eq!(
        requests[3],
        (
            format!("/jobs/{JOB_ID}/approvals/{CALL_1}"),
            json!({"decision": "reject", "feedback": "不要覆盖该文件"})
        )
    );
    assert_eq!(
        requests[4].0,
        format!("/product/sessions/{SESS_ID}/messages")
    );
    assert_eq!(requests[4].1["content"], "/plan 整理测试");

    cx.quit();
    server_task.abort();
}
