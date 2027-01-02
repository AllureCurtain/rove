import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createJob,
  fetchRunReport,
  isStreamCursorExpired,
  listProviderModels,
  listRuns,
  openJobStream,
  openProductEventStream,
  RoveApiError,
  stopSubagent,
  submitApproval,
  submitPlanApproval,
  testProvider,
} from "./rove-client";

describe("rove client", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("uses the authenticated loopback transport injected by Desktop", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ job_id: "job-1", run_id: "run-1" }),
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    await createJob({
      message: "desktop run",
      model: "fake",
      max_steps: 1,
      approval: "ask",
    });

    expect(fetchMock.mock.calls[0]?.[0]).toBe("http://127.0.0.1:49152/jobs");
    const headers = new Headers(fetchMock.mock.calls[0]?.[1]?.headers);
    expect(headers.get("authorization")).toBe("Bearer desktop-secret");
    expect(headers.get("content-type")).toBe("application/json");
  });

  it("parses authenticated Desktop SSE frames and exposes canonical event ids", async () => {
    const encoder = new TextEncoder();
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(encoder.encode(": keep-alive\r\n"));
        controller.enqueue(
          encoder.encode(
            "id: 7\r\nevent: run_completed\r\ndata: {\"type\":\"run_completed\"}\r\n\r\n",
          ),
        );
        controller.close();
      },
    });
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      body,
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    const source = openJobStream("job/1");
    const message = await new Promise<MessageEvent<string>>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error("Desktop SSE event timed out")), 1_000);
      source.addEventListener("run_completed", ((event: MessageEvent<string>) => {
        clearTimeout(timeout);
        source.close();
        resolve(event);
      }) as EventListener);
    });

    expect(message.data).toBe('{"type":"run_completed"}');
    expect(message.lastEventId).toBe("7");
    expect(fetchMock.mock.calls[0]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/jobs/job%2F1/events",
    );
    const headers = new Headers(fetchMock.mock.calls[0]?.[1]?.headers);
    expect(headers.get("authorization")).toBe("Bearer desktop-secret");
    expect(headers.get("accept")).toBe("text/event-stream");
  });

  it("reconnects Desktop SSE from the last canonical event without resubmitting", async () => {
    const encoder = new TextEncoder();
    const stream = (frame: string) =>
      new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(encoder.encode(frame));
          controller.close();
        },
      });
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        body: stream('id: 7\nevent: model_delta\ndata: {"type":"model_delta","delta":"a"}\n\n'),
      })
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        body: stream('id: 8\nevent: run_completed\ndata: {"type":"run_completed"}\n\n'),
      });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    const source = openJobStream("job-1");
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error("Desktop SSE reconnect timed out")), 3_000);
      source.addEventListener("run_completed", (() => {
        clearTimeout(timeout);
        source.close();
        resolve();
      }) as EventListener);
    });

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock.mock.calls[1]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/jobs/job-1/events?after=7",
    );
    for (const call of fetchMock.mock.calls) {
      const headers = new Headers(call[1]?.headers);
      expect(headers.get("authorization")).toBe("Bearer desktop-secret");
    }
  });

  it("announces an open product stream once its body is being consumed", async () => {
    const encoder = new TextEncoder();
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(encoder.encode(": keep-alive\n\n"));
        controller.close();
      },
    });
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, status: 200, body });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    const source = openProductEventStream();
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(
        () => reject(new Error("product SSE open timed out")),
        1_000,
      );
      source.addEventListener("open", () => {
        clearTimeout(timeout);
        source.close();
        resolve();
      });
    });

    expect(fetchMock.mock.calls[0]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/product/events",
    );
  });

  it("drops an expired cursor so the 409 cannot repeat forever", async () => {
    const encoder = new TextEncoder();
    const frame = (seq: number, kind: string) =>
      new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(
            encoder.encode(
              `id: ${seq}\nevent: ${kind}\ndata: {"v":1,"type":"${kind}","seq":${seq}}\n\n`,
            ),
          );
          controller.close();
        },
      });
    let served = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      // Any resumption is refused: the server has already trimmed the window
      // this cursor belongs to, so a client that keeps it never makes progress.
      if (input.toString().includes("after=")) {
        return { ok: false, status: 409, body: null };
      }
      served += 1;
      return {
        ok: true,
        status: 200,
        body:
          served === 1
            ? frame(7, "session.created")
            : frame(9, "session.deleted"),
      };
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    const source = openProductEventStream();
    const expired: Event[] = [];
    source.addEventListener("error", ((event: Event) => {
      if (isStreamCursorExpired(event)) {
        expired.push(event);
      }
    }) as EventListener);
    await new Promise<void>((resolve, reject) => {
      const timeout = setTimeout(
        () => reject(new Error("product SSE resync timed out")),
        5_000,
      );
      source.addEventListener("session.deleted", (() => {
        clearTimeout(timeout);
        source.close();
        resolve();
      }) as EventListener);
    });

    expect(expired).toHaveLength(1);
    expect(fetchMock.mock.calls[1]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/product/events?after=7",
    );
    expect(fetchMock.mock.calls[2]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/product/events",
    );
  });

  it("commits a stream id with its event instead of when the id line arrives", async () => {
    const encoder = new TextEncoder();
    let attempt = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      attempt += 1;
      if (attempt === 1) {
        return {
          ok: true,
          status: 200,
          body: new ReadableStream<Uint8Array>({
            start(controller) {
              // The id and the body arrive, then the connection dies before the
              // blank line that would have ended the frame. Nothing was
              // delivered, so nothing may be committed as the resume cursor.
              controller.enqueue(
                encoder.encode(
                  'id: 7\nevent: session.created\ndata: {"v":1,"type":"session.created","seq":7}\n',
                ),
              );
            },
            pull(controller) {
              controller.error(new Error("connection reset"));
            },
          }),
        };
      }
      return {
        ok: true,
        status: 200,
        body: new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(
              encoder.encode(
                'id: 7\nevent: session.created\ndata: {"v":1,"type":"session.created","seq":7}\n\n',
              ),
            );
            controller.close();
          },
        }),
      };
    });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("window", {
      __ROVE_API_URL__: "http://127.0.0.1:49152",
      __ROVE_TOKEN__: "desktop-secret",
    });

    const source = openProductEventStream();
    const delivered = await new Promise<MessageEvent<string>>((resolve, reject) => {
      const timeout = setTimeout(
        () => reject(new Error("product SSE resync timed out")),
        5_000,
      );
      source.addEventListener("session.created", ((event: MessageEvent<string>) => {
        clearTimeout(timeout);
        source.close();
        resolve(event);
      }) as EventListener);
    });

    expect(fetchMock.mock.calls[1]?.[0]?.toString()).toBe(
      "http://127.0.0.1:49152/product/events",
    );
    expect(delivered.lastEventId).toBe("7");
  });

  it("uses the browser EventSource when no Desktop transport is injected", () => {
    const constructed: string[] = [];
    class FakeEventSource {
      constructor(url: string) {
        constructed.push(url);
      }
      addEventListener(): void {}
      close(): void {}
    }
    vi.stubGlobal("EventSource", FakeEventSource);

    expect(openProductEventStream()).toBeInstanceOf(FakeEventSource);
    expect(constructed).toEqual(["/api/product/events"]);
  });

  it("posts a subagent stop to the job subagents endpoint", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 6,
        pending_approvals: [],
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await stopSubagent("job/1", "call/1");

    expect(fetchMock).toHaveBeenCalledWith(
      "/api/jobs/job%2F1/subagents/call%2F1/stop",
      { method: "POST" },
    );
  });

  it("surfaces a settled subagent's 404 as a typed error, not a crash", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: false,
      status: 404,
      text: async () => JSON.stringify({
        code: "subagent_not_found",
        error: "subagent call-9 is not running",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await expect(stopSubagent("job-1", "call-9")).rejects.toMatchObject({
      name: "RoveApiError",
      status: 404,
      code: "subagent_not_found",
    } satisfies Partial<RoveApiError>);
  });

  it("posts approval decisions to the job approval endpoint", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 4,
        pending_approvals: [],
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await submitApproval("job/1", "call/1", "approve");

    expect(fetchMock).toHaveBeenCalledWith(
      "/api/jobs/job%2F1/approvals/call%2F1",
      {
        method: "POST",
        headers: {
          "content-type": "application/json",
        },
        body: JSON.stringify({ decision: "approve" }),
      },
    );
  });

  it("sends approval policy when creating a job", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await createJob({
      message: "write file",
      model: "fake",
      max_steps: 2,
      approval: "ask",
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/jobs", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        message: "write file",
        model: "fake",
        max_steps: 2,
        approval: "ask",
      }),
    });
  });

  it("sends provider profile when creating a job", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await createJob({
      message: "run against relay",
      model: "relay/deepseek-v3.2",
      max_steps: 2,
      approval: "ask",
      provider: {
        provider_type: "openai",
        api_base: "https://gateway.test/v1",
        api_key_env: "GATEWAY_API_KEY",
      },
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/jobs", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        message: "run against relay",
        model: "relay/deepseek-v3.2",
        max_steps: 2,
        approval: "ask",
        provider: {
          provider_type: "openai",
          api_base: "https://gateway.test/v1",
          api_key_env: "GATEWAY_API_KEY",
        },
      }),
    });
  });

  it("sends non-OpenAI provider profiles when creating a job", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await createJob({
      message: "run claude",
      model: "claude-3-5-haiku-latest",
      provider: {
        provider_type: "anthropic",
        api_base: "https://api.anthropic.com",
        api_key_env: "ANTHROPIC_API_KEY",
      },
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/jobs", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        message: "run claude",
        model: "claude-3-5-haiku-latest",
        provider: {
          provider_type: "anthropic",
          api_base: "https://api.anthropic.com",
          api_key_env: "ANTHROPIC_API_KEY",
        },
      }),
    });
  });

  it("tests provider profiles without sending key values", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        status: "pass",
        provider: "gateway.test",
        provider_type: "openai",
        api_base: "https://gateway.test/v1",
        key_env: "GATEWAY_API_KEY",
        key_present: true,
        model: "relay/deepseek-v3.2",
        model_present: true,
        models_count: 8,
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const result = await testProvider({
      provider: {
        provider_type: "openai",
        api_base: "https://gateway.test/v1",
        api_key_env: "GATEWAY_API_KEY",
      },
      model: "relay/deepseek-v3.2",
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/providers/test", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        provider: {
          provider_type: "openai",
          api_base: "https://gateway.test/v1",
          api_key_env: "GATEWAY_API_KEY",
        },
        model: "relay/deepseek-v3.2",
      }),
    });
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain("secret");
    expect(result.model_present).toBe(true);
  });

  it("lists provider models without sending key values", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        provider: "gateway.test",
        provider_type: "openai",
        api_base: "https://gateway.test/v1",
        key_env: "GATEWAY_API_KEY",
        key_present: true,
        models: ["relay/deepseek-v3.2", "official/gpt-compatible"],
        models_count: 2,
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const result = await listProviderModels({
      provider: {
        provider_type: "openai",
        api_base: "https://gateway.test/v1",
        api_key_env: "GATEWAY_API_KEY",
      },
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/providers/models", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        provider: {
          provider_type: "openai",
          api_base: "https://gateway.test/v1",
          api_key_env: "GATEWAY_API_KEY",
        },
      }),
    });
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain("secret");
    expect(result.models).toEqual([
      "relay/deepseek-v3.2",
      "official/gpt-compatible",
    ]);
    expect(result.models_count).toBe(2);
  });

  it("preserves typed provider failure codes without exposing arbitrary bodies", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: false,
      status: 429,
      text: async () => JSON.stringify({
        code: "provider_rate_limited",
        error: "provider rate limited the inventory request",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const request = testProvider({
      provider: {
        provider_type: "fake",
        api_base: "",
      },
    });
    await expect(request).rejects.toMatchObject({
      name: "RoveApiError",
      status: 429,
      code: "provider_rate_limited",
      message: "provider rate limited the inventory request",
    } satisfies Partial<RoveApiError>);
  });

  it("sends resume mode when creating a resumed job", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-2",
        resumed_from_run_id: "run-1",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await createJob({
      message: "continue",
      model: "fake",
      max_steps: 4,
      approval: "ask",
      resume: "latest",
    });

    expect(fetchMock).toHaveBeenCalledWith("/api/jobs", {
      method: "POST",
      headers: {
        "content-type": "application/json",
      },
      body: JSON.stringify({
        message: "continue",
        model: "fake",
        max_steps: 4,
        approval: "ask",
        resume: "latest",
      }),
    });
  });

  it("fetches recent runs", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        runs: [
          {
            run_id: "run-1",
            session_id: "session-1",
            job_id: "job-1",
            status: "done",
            last_event_seq: 5,
            has_report: true,
          },
        ],
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const result = await listRuns(25);

    expect(fetchMock).toHaveBeenCalledWith("/api/runs?limit=25");
    expect(result.runs[0].run_id).toBe("run-1");
  });

  it("fetches a run report", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        session_id: "session-1",
        job_id: "job-1",
        run_id: "run-1",
        workspace_root: "D:/workspace",
        workspace_kind: "folder",
        model_id: "fake",
        status: "success",
        termination_reason: "final",
        steps: 1,
        total_usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
        tool_calls: 0,
        tool_failures: 0,
        tool_mutations: [],
        output: "done",
        timestamp: "2026-05-30T00:00:00Z",
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const result = await fetchRunReport("run/1");

    expect(fetchMock).toHaveBeenCalledWith("/api/runs/run%2F1/report");
    expect(result.output).toBe("done");
  });

  it("submits plan approvals with explicit action, mode, feedback, and step comments", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 5,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      }),
    });
    vi.stubGlobal("fetch", fetchMock);

    await submitPlanApproval(
      "job-1",
      "approval-1",
      "auto",
      {
        feedback: "keep tests tight",
        stepComments: [{ step_id: "1", comment: "check edge case" }],
      },
      "approve",
    );
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/jobs/job-1/plan-approvals/approval-1",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          action: "approve",
          mode: "auto",
          feedback: "keep tests tight",
          step_comments: [{ step_id: "1", comment: "check edge case" }],
        }),
      }),
    );

    await submitPlanApproval(
      "job-1",
      "approval-1",
      "revise",
      {
        feedback: "add rollback step",
        stepComments: [{ step_id: "2", comment: "verify error path" }],
      },
      "revise",
    );
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/jobs/job-1/plan-approvals/approval-1",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          action: "revise",
          feedback: "add rollback step",
          step_comments: [{ step_id: "2", comment: "verify error path" }],
        }),
      }),
    );

    await submitPlanApproval(
      "job-1",
      "approval-1",
      "end_discussion",
      { feedback: "pause here" },
      "end_discussion",
    );
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/jobs/job-1/plan-approvals/approval-1",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          action: "end_discussion",
          feedback: "pause here",
        }),
      }),
    );

    await submitPlanApproval("job-1", "approval-1", "reject", {
      feedback: "not safe",
    });
    expect(fetchMock).toHaveBeenLastCalledWith(
      "/api/jobs/job-1/plan-approvals/approval-1",
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          action: "reject",
          mode: "reject",
          feedback: "not safe",
        }),
      }),
    );
  });
});
