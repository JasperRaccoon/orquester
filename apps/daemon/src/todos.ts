import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname, sep } from "node:path";
import type { TodoScope } from "@orquester/api";
import { type TodoRecord, type TodosFile, parseTodosConfig } from "@orquester/config";

export class TodoError extends Error {
  constructor(public status: number, message: string) {
    super(message);
    this.name = "TodoError";
  }
}

/**
 * Daemon-owned to-do lists. In-memory map mirrored to `todos.json` with an atomic
 * tmp+rename write and reloaded on boot — the same durability model as the session index.
 * `lifecycle` emits "created" | "updated" | "deleted", each with the TodoRecord.
 */
export class TodoListManager {
  private readonly todos = new Map<string, TodoRecord>();
  /** What of the file this build cannot use (records, top-level keys), written back verbatim. */
  private kept: Pick<TodosFile, "rejected" | "extra"> = { rejected: [], extra: {} };
  /** True when the file may hold lists and could not be read or moved aside: changes are refused this run. */
  private blocked = false;
  readonly lifecycle = new EventEmitter();

  constructor(
    private readonly indexPath: string,
    private readonly logger: Pick<Console, "warn"> = console
  ) {}

  /**
   * Read the index. Never throws: a missing file is the first run, a record this build cannot read
   * stays in the file, a file that does not parse is moved aside, and one that cannot be read or
   * moved makes the lists read-only for this run.
   */
  async load(): Promise<void> {
    let text: string;
    try {
      text = await readFile(this.indexPath, "utf8");
    } catch (error) {
      if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return;
      this.blocked = true;
      this.logger.warn(`Failed to read todos index; to-do lists are read-only until the next start: ${String(error)}`);
      return;
    }
    try {
      const { todos, rejected, extra } = parseTodosConfig(JSON.parse(text));
      this.todos.clear();
      for (const rec of todos) this.todos.set(rec.id, rec);
      this.kept = { rejected, extra };
      if (rejected.length > 0) {
        this.logger.warn(`todos.json: ${rejected.length} list(s) this build cannot read are not listed; they stay in the file untouched.`);
      }
    } catch (error) {
      await this.quarantine(error instanceof Error ? error.message : String(error));
    }
  }

  private async quarantine(detail: string): Promise<void> {
    const aside = `${this.indexPath}.corrupt-${new Date().toISOString().replace(/[:.]/g, "-")}`;
    try {
      await rename(this.indexPath, aside);
      this.logger.warn(`todos.json did not parse (${detail}); it was moved to ${aside}, and the lists start empty.`);
    } catch {
      this.blocked = true;
      this.logger.warn(`todos.json did not parse (${detail}) and could not be moved aside; to-do lists are read-only until the next start.`);
    }
  }

  private assertWritable(): void {
    if (this.blocked) throw new TodoError(503, "The to-do lists file could not be read, so nothing can be changed until the daemon restarts.");
  }

  /** The write in flight (or the last one): every persist runs after it, never beside it. */
  private writing: Promise<void> = Promise.resolve();

  /**
   * Write the index. Serialized: overlapping changes (an agent's toggles, a UI edit) each queue one
   * write behind the previous, which reads the map when it starts — so two writes never share the
   * tmp file, and the last write on disk holds the newest state.
   */
  private persist(): Promise<void> {
    const next = this.writing.then(() => this.writeIndex());
    this.writing = next;
    return next;
  }

  private async writeIndex(): Promise<void> {
    const tmpPath = `${this.indexPath}.tmp`;
    try {
      await mkdir(dirname(this.indexPath), { recursive: true });
      const data = { version: 1 as const, todos: [...this.todos.values(), ...this.kept.rejected], ...this.kept.extra };
      await writeFile(tmpPath, `${JSON.stringify(data, null, 2)}\n`, "utf8");
      await rename(tmpPath, this.indexPath);
    } catch (error) {
      console.error("Failed to persist todos index", error);
    }
  }

  list(scope: TodoScope, refKey: string): TodoRecord[] {
    return [...this.todos.values()]
      .filter((t) => t.scope === scope && t.refKey === refKey)
      .sort((a, b) => (a.createdAt < b.createdAt ? -1 : a.createdAt > b.createdAt ? 1 : a.id < b.id ? -1 : 1));
  }

  get(id: string): TodoRecord | undefined {
    return this.todos.get(id);
  }

  async create(scope: TodoScope, refKey: string, name?: string): Promise<TodoRecord> {
    this.assertWritable();
    if (scope !== "workspace" && scope !== "project") throw new TodoError(400, "invalid scope");
    if (typeof refKey !== "string" || !refKey) throw new TodoError(400, "refKey required");
    if (name != null && typeof name !== "string") throw new TodoError(400, "name must be a string");
    const now = new Date().toISOString();
    const record: TodoRecord = {
      id: randomUUID(),
      name: name?.trim() || "Untitled",
      scope,
      refKey,
      body: "",
      createdAt: now,
      updatedAt: now
    };
    this.todos.set(record.id, record);
    await this.persist();
    this.lifecycle.emit("created", record);
    return record;
  }

  async update(id: string, patch: { name?: string; body?: string }): Promise<TodoRecord> {
    this.assertWritable();
    const record = this.todos.get(id);
    if (!record) throw new TodoError(404, "todo not found");
    for (const key of ["name", "body"] as const) {
      if (patch[key] !== undefined && typeof patch[key] !== "string") throw new TodoError(400, `${key} must be a string`);
    }
    if (patch.name !== undefined) record.name = patch.name.trim() || "Untitled";
    if (patch.body !== undefined) record.body = patch.body;
    record.updatedAt = new Date().toISOString();
    await this.persist();
    this.lifecycle.emit("updated", record);
    return record;
  }

  async delete(id: string): Promise<void> {
    this.assertWritable();
    const record = this.todos.get(id);
    if (!record) throw new TodoError(404, "todo not found");
    this.todos.delete(id);
    await this.persist();
    this.lifecycle.emit("deleted", record);
  }

  async deleteByProjectPath(path: string): Promise<void> {
    const removed = [...this.todos.values()].filter((t) => t.scope === "project" && t.refKey === path);
    if (removed.length === 0) return;
    for (const r of removed) this.todos.delete(r.id);
    await this.persist();
    for (const r of removed) this.lifecycle.emit("deleted", r);
  }

  async deleteByWorkspace(name: string, workspacePath: string): Promise<void> {
    const prefix = workspacePath + sep;
    const removed = [...this.todos.values()].filter(
      (t) =>
        (t.scope === "workspace" && t.refKey === name) ||
        (t.scope === "project" && (t.refKey === workspacePath || t.refKey.startsWith(prefix)))
    );
    if (removed.length === 0) return;
    for (const r of removed) this.todos.delete(r.id);
    await this.persist();
    for (const r of removed) this.lifecycle.emit("deleted", r);
  }
}
