/**
 * Switching servers: nothing the previous server still answers, and none of its to-do tabs,
 * reaches the newly selected one.
 */

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import type { DesktopSummary, ProjectSummary, WorkspaceSummary } from "@orquester/api";

import { ApiError, type ApiClient } from "../lib/api-client.ts";
import type { UiConnection } from "../types";
import { useAppStore } from "./app.ts";

const connection = (id: string): UiConnection => ({ id, name: id, kind: "local", endpoint: "unix:/x", status: "disconnected" });
const store = () => useAppStore.getState();
const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
const connect = store().connect;

/** The requests the previous server has not answered yet, by client method. */
let pending: Map<string, { answer: (value: unknown) => void; fail: (error: unknown) => void }>;
let api: ApiClient;

beforeEach(async () => {
  pending = new Map();
  // Every request of the previous server's client waits for the test.
  api = new Proxy({ connection: connection("previous") } as Record<string, unknown>, {
    get: (target, method: string) =>
      target[method] ??
      (() => new Promise((answer, fail) => pending.set(method, { answer, fail })))
  }) as unknown as ApiClient;
  useAppStore.setState({ connect: async () => undefined, connectionStatus: "disconnected" });
  await store().initConnections({
    localConnection: connection("next"),
    // The next server never answers either: only the switch itself changes the state.
    localTransporter: { kind: "stub", request: () => new Promise(() => undefined) } as never,
    defaultUseTitlebar: false
  });
  useAppStore.setState({
    api,
    activeConnectionId: "previous",
    connections: [connection("next"), connection("previous")],
    authPrompt: null,
    todos: [],
    todoTabsByContext: {},
    activeTabByProject: {}
  });
});

test("late answers of the previous server change nothing", async () => {
  const loads = Promise.all([
    store().loadWorkspaces(),
    store().loadSessions(),
    store().loadAccounts(),
    store().loadRegistry(),
    store().loadAgentAccounts(),
    store().loadAgentPrefs(),
    store().loadProtectArchived(),
    store().loadTodos("workspace", "work")
  ]);
  await store().selectConnection("next");
  const before = store();
  pending.get("listWorkspaces")!.answer([{ name: "old", path: "/old" } as WorkspaceSummary]);
  pending.get("listSessions")!.answer([{ id: "s-old" }]);
  pending.get("listAccounts")!.answer([{ id: "a-old" }]);
  pending.get("listRegistry")!.answer({ shells: [] });
  pending.get("getAgentAccounts")!.answer({ agents: {} });
  pending.get("getAppConfig")!.answer({ agents: { claudeTimeoutMinutes: 77 } });
  pending.get("getDaemonConfig")!.answer({ protectArchivedData: true });
  pending.get("listTodos")!.answer([{ id: "t-old", scope: "workspace", refKey: "work" }]);
  await loads;
  assert.deepEqual(store(), before);
});

test("a late refusal of the previous server asks for no sign-in", async () => {
  const load = store().loadWorkspaces();
  await store().selectConnection("next");
  pending.get("listWorkspaces")!.fail(new ApiError(401, "GET", "/api/workspaces"));
  await load;
  assert.equal(store().authPrompt, null);
  assert.notEqual(store().connectionStatus, "error");
  assert.equal(store().workspacesLoading, false);
});

test("a connect the previous server answers late does not take the app back to it", async () => {
  useAppStore.setState({ connect });
  void store().connect();
  void store().selectConnection("next");
  pending.get("health")!.answer({ ok: true });
  pending.get("authInfo")!.answer(null);
  await settle();
  assert.equal(pending.has("info"), false);
  assert.equal(store().api?.connection.id, "next");
});

test("a session created on the previous server gets no tab on the next one", async () => {
  const opening = store().openTab({ kind: "shell", refId: "bash" });
  await store().selectConnection("next");
  pending.get("createSession")!.answer({ id: "s-old", projectPath: "/old" });
  assert.equal((await opening)?.id, "s-old");
  assert.deepEqual(store().sessions, []);
});

test("a project created on the previous server runs no setup command on the next one", async () => {
  useAppStore.setState({ currentWorkspace: "work", currentProject: null });
  const created = store().createProjectWithCommand({ source: "empty", name: "app" }, "git clone 'u' .");
  await store().selectConnection("next");
  pending.get("createProject")!.answer({ name: "app", path: "/work/app", workspace: "work" });
  await assert.rejects(created, { name: "ProjectSetupError" });
  assert.equal(store().currentProject, null);
});

test("a project deleted on the previous server stays open on the next one", async () => {
  const project = { name: "app", path: "/work/app", workspace: "work" } as ProjectSummary;
  const deleted = store().deleteProject(project);
  await store().selectConnection("next");
  useAppStore.setState({ currentProject: project });
  pending.get("deleteProject")!.answer(undefined);
  await deleted;
  assert.equal(store().currentProject, project);
});

test("a workspace or project archived on the previous server stays open on the next one", async () => {
  const project = { name: "app", path: "/work/app", workspace: "work" } as ProjectSummary;
  const archived = Promise.all([store().setWorkspaceArchived("work", true), store().setProjectArchived(project, true)]);
  await store().selectConnection("next");
  useAppStore.setState({ currentWorkspace: "work", currentProject: project });
  pending.get("updateWorkspace")!.answer(undefined);
  pending.get("updateProject")!.answer(undefined);
  await settle();
  assert.equal(store().currentWorkspace, "work");
  assert.equal(store().currentProject, project);
  await archived;
});

test("a desktop launch the previous server answers late opens nothing on the next one", async () => {
  const desktop = { id: "d-1", projectPath: "/work/app", apps: [] } as unknown as DesktopSummary;
  const created = store().createDesktopWithApp({} as never);
  const launched = store().launchIntoDesktop(desktop.id, {} as never);
  await store().selectConnection("next");
  // Projects of two servers can share a path, and the user is on another tab of this one.
  useAppStore.setState({ desktops: [desktop], activeTabByProject: { "/work/app": "s-1" } });
  const before = store();
  pending.get("createDesktop")!.answer({ ...desktop, id: "d-old" });
  await created;
  assert.deepEqual(store(), before);
  pending.get("launchDesktopApp")!.answer({ id: "app-old" });
  await launched;
  assert.deepEqual(store(), before);
});

test("a late agent-settings save of the previous server is not what the next one goes back to", async () => {
  const older = store().updateAgentPrefs({ ...store().appConfig.agents, claudeTimeoutMinutes: 45 });
  const answerOlder = pending.get("updateAppConfig")!.answer;
  await store().selectConnection("next");
  const saved = { ...store().appConfig.agents, claudeTimeoutMinutes: 10 };
  useAppStore.setState((state) => ({ api, appConfig: { ...state.appConfig, agents: saved } }));
  const newer = store().updateAgentPrefs({ ...saved, claudeTimeoutMinutes: 20 });
  answerOlder({});
  await older;
  pending.get("updateAppConfig")!.fail(new Error("offline"));
  await assert.rejects(newer);
  assert.equal(store().appConfig.agents, saved);
});

test("the previous server's to-do tabs and lists go with it", async () => {
  useAppStore.setState({
    todos: [{ id: "t1", scope: "workspace", refKey: "work", name: "List" }] as never,
    todoTabsByContext: { work: [{ id: "tab-1", todoId: "t1", title: "List" }] },
    activeTabByProject: { work: "tab-1" }
  });
  await store().selectConnection("next");
  assert.deepEqual(store().todos, []);
  assert.deepEqual(store().todoTabsByContext, {});
  assert.equal(store().activeTabByProject.work, null);
});
