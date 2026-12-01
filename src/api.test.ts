import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const invoke = vi.fn(async () => null);
const listen = vi.fn(async () => () => {});
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...(a as [])) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...a: unknown[]) => listen(...(a as [])) }));

const { tauriApi, ORCHESTRATOR_EVENT } = await import("./api");

/** Commands registered in `tauri::generate_handler![...]` (src-tauri/src/lib.rs). */
function registeredCommands(): string[] {
  const lib = readFileSync(resolve(__dirname, "../src-tauri/src/lib.rs"), "utf8");
  return [...lib.matchAll(/commands::(\w+),/g)].map((m) => m[1]);
}

describe("Tauri IPC contract", () => {
  beforeEach(() => invoke.mockClear());

  it("wraps every one of the 48 registered IPC commands with the right argument names", async () => {
    const calls: [string, Record<string, unknown> | undefined][] = [];
    invoke.mockImplementation((async (cmd: string, args?: Record<string, unknown>) => {
      calls.push([cmd, args]);
      return null;
    }) as never);

    await tauriApi.listProjects();
    await tauriApi.createProject("p", "/r");
    await tauriApi.selectProject("pid");
    await tauriApi.listSessions("pid");
    await tauriApi.createSession("pid", "t");
    await tauriApi.getMessages("sid");
    await tauriApi.sendMessage("pid", null, "hi");
    await tauriApi.saveAttachment("pid", { name: "shot.png", mimeType: "image/png", dataBase64: "AAAA" });
    await tauriApi.readAttachmentDataUrl("/tmp/shot.png");
    await tauriApi.pasteClipboardAttachments("pid");
    await tauriApi.getActivePlan("pid");
    await tauriApi.listPlans("pid");
    await tauriApi.approvePlan("plan", false);
    await tauriApi.runPlanAutonomous("plan");
    await tauriApi.getPlanRunState("plan");
    await tauriApi.getWorkerRuns("pid");
    await tauriApi.getOverseerContext("plan");
    await tauriApi.updatePlanOptions("plan", "parallel_parts", 4, true);
    await tauriApi.updatePlanCapabilities("plan", [
      {
        daihon_check_id: "s1-c1",
        title: "アプリ一覧を出せる",
        mode: "auto",
        origin: "proposed",
        status: "unstarted",
      },
    ]);
    await tauriApi.markManualCapability("plan", "s1-c2", true, null);
    await tauriApi.generateManualGuide("plan", "s1-c2");
    await tauriApi.approvePart("plan", "core-impl");
    await tauriApi.requestPartRevision("plan", "core-impl", "エラー処理を追加して");
    await tauriApi.getPartDiff("plan", "core-impl");
    await tauriApi.listPendingQuestions("pid");
    await tauriApi.answerClarification("q-1", [{ question_id: "q1", answer: "macOS" }], false);
    await tauriApi.sendTestNotification();
    await tauriApi.searchMemory("q", "pid", 5);
    await tauriApi.recordDecision({ project_id: "p", session_id: null, title: "t", conclusion: "c", rationale: null, tradeoffs: null, source_ref: null });
    await tauriApi.recordTerm({ project_id: "p", session_id: null, term: "t", meaning: "m", context: null, source_ref: null });
    await tauriApi.listDecisions(null);
    await tauriApi.listTerms("pid");
    await tauriApi.getDaihonSnapshot("/r");
    await tauriApi.runDaihonWatch("/r", "s");
    await tauriApi.ensureDaihonWatch("pid");
    await tauriApi.markDaihonCheck("pid", "scen-1", "s1-c2", false, "化けた");
    await tauriApi.getContextGraph({ keyword: "x" });
    await tauriApi.getRuntimeLogs();
    await tauriApi.clearRuntimeLogs();
    await tauriApi.getActiveAgents();
    await tauriApi.getSettings();
    await tauriApi.updateSettings({ max_course_corrections: 3 });
    await tauriApi.listAvailableModels();
    await tauriApi.getDaemonStatus();
    await tauriApi.installDaemon();
    await tauriApi.uninstallDaemon();
    await tauriApi.startDaemon();
    await tauriApi.stopDaemon();

    const used = calls.map(([c]) => c);
    const registered = registeredCommands();
    expect(registered).toHaveLength(48);
    expect(new Set(used)).toEqual(new Set(registered));

    const args = Object.fromEntries(calls);
    expect(args.save_attachment).toEqual({
      projectId: "pid",
      name: "shot.png",
      mimeType: "image/png",
      dataBase64: "AAAA",
      sourcePath: null,
    });
    expect(args.read_attachment_data_url).toEqual({ path: "/tmp/shot.png" });
    expect(args.paste_clipboard_attachments).toEqual({ projectId: "pid" });
    expect(args.update_plan_capabilities).toEqual({
      planId: "plan",
      capabilities: [
        {
          daihon_check_id: "s1-c1",
          title: "アプリ一覧を出せる",
          mode: "auto",
          origin: "proposed",
          status: "unstarted",
        },
      ],
    });
    expect(args.list_pending_questions).toEqual({ projectId: "pid" });
    expect(args.answer_clarification).toEqual({
      questionId: "q-1",
      answers: [{ question_id: "q1", answer: "macOS" }],
      skip: false,
    });
    expect(args.update_plan_options).toEqual({
      planId: "plan",
      executionStrategy: "parallel_parts",
      maxParallelWorkers: 4,
      requirePartApproval: true,
    });
    expect(args.approve_part).toEqual({ planId: "plan", partKey: "core-impl" });
    expect(args.mark_manual_capability).toEqual({
      planId: "plan",
      daihonCheckId: "s1-c2",
      passed: true,
      reason: null,
    });
    expect(args.generate_manual_guide).toEqual({ planId: "plan", daihonCheckId: "s1-c2" });
    expect(args.mark_daihon_check).toEqual({
      projectId: "pid",
      scenarioId: "scen-1",
      checkId: "s1-c2",
      passed: false,
      reason: "化けた",
    });
    expect(args.request_part_revision).toEqual({
      planId: "plan",
      partKey: "core-impl",
      feedback: "エラー処理を追加して",
    });
    expect(args.get_part_diff).toEqual({ planId: "plan", partKey: "core-impl" });
    expect(args.ensure_daihon_watch).toEqual({ projectId: "pid" });
    expect(args.create_project).toEqual({ name: "p", rootPath: "/r", description: null });
    expect(args.send_message).toEqual({ projectId: "pid", sessionId: null, content: "hi" });
    expect(args.approve_plan).toEqual({ planId: "plan", autoRun: false });
    expect(args.run_plan_autonomous).toEqual({ planId: "plan" });
    expect(args.get_worker_runs).toEqual({ projectId: "pid", planId: null });
    expect(args.search_memory).toEqual({ query: "q", projectHint: "pid", limit: 5 });
    expect(args.record_term).toHaveProperty("input.term", "t");
    expect(args.run_daihon_watch).toEqual({ projectRoot: "/r", scenario: "s" });
    expect(args.get_context_graph).toEqual({ filter: { keyword: "x" } });
    expect(args.update_settings).toEqual({ patch: { max_course_corrections: 3 } });
    expect(args.list_plans).toEqual({ projectId: "pid" });
  });

  it("subscribes to the orchestrator event channel", async () => {
    const handler = vi.fn();
    await tauriApi.onOrchestratorEvent(handler);
    expect(listen).toHaveBeenCalledWith(ORCHESTRATOR_EVENT, expect.any(Function));
    const cb = (listen.mock.calls[0] as unknown as [string, (e: { payload: unknown }) => void])[1];
    cb({ payload: { type: "plan_failed", plan_id: "x", reason: "r" } });
    expect(handler).toHaveBeenCalledWith({ type: "plan_failed", plan_id: "x", reason: "r" });
  });
});
