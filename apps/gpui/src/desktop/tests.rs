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
    api.decide(&live.job, gate.route, &gate.id, true)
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
    api.decide(job, gate.route, &gate.id, false).await.unwrap();
    let rejected = finished_history(&api, &workspace, &session, 2).await;
    assert_eq!(rejected.turns[1].status, "计划未获批准，任务已结束");

    let separate = api.create_session(&workspace).await.unwrap().id;
    api.send(&separate, "停止这次任务", "third", &[])
        .await
        .unwrap();
    let third = pending_plan(&api, &workspace, &separate).await;
    api.decide(&third.live().unwrap().job, "cancel", "", false)
        .await
        .unwrap();
    let stopped = finished_history(&api, &workspace, &separate, 1).await;
    // Cancellation also rejects outstanding plan requests. Either signal can
    // reach the Engine first, but neither permits the plan to execute.
    assert!(matches!(
        stopped.turns[0].status,
        "已停止" | "计划未获批准，任务已结束"
    ));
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
