import { act } from "@testing-library/react";
import type { KantokuApi, OrchestratorEvent } from "../api";
import { createMockApi, type MockData, type MockOptions } from "../mockApi";

/**
 * A mock API whose orchestrator events can be pushed by the test, plus the
 * mock's own simulated events (autonomous run) when wanted.
 */
export function fakeApi(options: MockOptions = {}, seed?: MockData) {
  const api = createMockApi({ stepDelayMs: 0, ...options }, seed);
  const handlers = new Set<(e: OrchestratorEvent) => void>();
  const original = api.onOrchestratorEvent.bind(api);
  api.onOrchestratorEvent = async (handler) => {
    handlers.add(handler);
    const un = await original(handler);
    return () => {
      handlers.delete(handler);
      un();
    };
  };
  const emit = async (event: OrchestratorEvent) => {
    await act(async () => {
      handlers.forEach((h) => h(event));
    });
  };
  return { api: api as KantokuApi & { data: MockData }, emit };
}
