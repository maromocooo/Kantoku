import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/** Types mirrored from the Rust IPC layer (src-tauri/src/commands.rs). */
export interface Project {
  id: string;
  name: string;
  root_path: string | null;
  description: string | null;
}

export interface Session {
  id: string;
  project_id: string;
  title: string | null;
  started_at: string;
  ended_at: string | null;
}

export interface Message {
  id: string;
  session_id: string;
  role: "user" | "assistant" | string;
  kind: string;
  content: string;
  created_at: string;
}

export interface PlanStep {
  id: string;
  position: number;
  title: string;
  status: string;
  assigned_agent: string | null;
  routing_reason: string | null;
}

export interface Plan {
  id: string;
  project_id: string;
  goal: string;
  status: string;
  approach: string | null;
  steps: PlanStep[];
}

export interface ChatResponse {
  session_id: string;
  intent: string;
  user_message: Message;
  reply: Message;
  plan: Plan | null;
}

export interface SettingsView {
  settings: { current_project_id: string | null };
}

export type OrchestratorEvent =
  | { type: "message_added"; message: Message }
  | { type: "plan_updated"; plan: Plan }
  | { type: string; [key: string]: unknown };

export const ORCHESTRATOR_EVENT = "kantoku://orchestrator";

export interface KantokuApi {
  listProjects(): Promise<Project[]>;
  createProject(name: string, rootPath: string | null): Promise<Project>;
  selectProject(projectId: string): Promise<Project>;
  getSettings(): Promise<SettingsView>;
  listSessions(projectId: string): Promise<Session[]>;
  getMessages(sessionId: string): Promise<Message[]>;
  sendMessage(projectId: string, sessionId: string | null, content: string): Promise<ChatResponse>;
  getActivePlan(projectId: string): Promise<Plan | null>;
  approvePlan(planId: string, autoRun: boolean): Promise<Plan>;
  onOrchestratorEvent(handler: (event: OrchestratorEvent) => void): Promise<UnlistenFn>;
}

export const tauriApi: KantokuApi = {
  listProjects: () => invoke("list_projects"),
  createProject: (name, rootPath) => invoke("create_project", { name, rootPath, description: null }),
  selectProject: (projectId) => invoke("select_project", { projectId }),
  getSettings: () => invoke("get_settings"),
  listSessions: (projectId) => invoke("list_sessions", { projectId }),
  getMessages: (sessionId) => invoke("get_messages", { sessionId }),
  sendMessage: (projectId, sessionId, content) =>
    invoke("send_message", { projectId, sessionId, content }),
  getActivePlan: (projectId) => invoke("get_active_plan", { projectId }),
  approvePlan: (planId, autoRun) => invoke("approve_plan", { planId, autoRun }),
  onOrchestratorEvent: (handler) =>
    listen<OrchestratorEvent>(ORCHESTRATOR_EVENT, (e) => handler(e.payload)),
};
