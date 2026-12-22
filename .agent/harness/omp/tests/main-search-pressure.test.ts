// Ngưỡng dò tìm của Main (FB-20261221-07): replay chuỗi tool thật qua binary cogain-fast thật, không mock.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import workflowContext from "../hooks/pre/workflow-context.ts";

type CallResult = { block?: boolean; reason?: string } | undefined;
type ResultOut = { additionalContext?: string } | undefined;
type Ctx = { agent: { kind: string; name: string }; cwd: string; sessionManager: { getSessionId: () => string; getSessionFile: () => undefined } };

function hooks() {
	const handlers: Record<string, (event: unknown, ctx: unknown) => unknown> = {};
	workflowContext({
		on: (name: string, fn: (event: unknown, ctx: unknown) => unknown) => {
			handlers[name] = fn;
		},
	} as never);
	return {
		call: (toolName: string, input: unknown, ctx: Ctx) => handlers.tool_call({ toolName, input }, ctx) as CallResult,
		result: (toolName: string, input: unknown, ctx: Ctx) =>
			handlers.tool_result({ toolName, input, isError: false, content: [{ type: "text", text: "ok" }] }, ctx) as ResultOut,
		beforeStart: (prompt: string, ctx: Ctx) => handlers.before_agent_start({ prompt }, ctx),
	};
}

function makeRoot(): string {
	const root = mkdtempSync(join(tmpdir(), "omp-search-pressure-"));
	mkdirSync(join(root, ".agent", "contracts"), { recursive: true });
	writeFileSync(join(root, ".agent", "contracts", "agent-registry.json"), "{}");
	return root;
}

function ctxOf(root: string, kind: string, name: string, sessionId: string): Ctx {
	return { agent: { kind, name }, cwd: root, sessionManager: { getSessionId: () => sessionId, getSessionFile: () => undefined } };
}

// 15 lượt Main đúng như phiên lỗi FB-20261221-07: skill, context, grep, rg, 5 read đoạn, read enum/entity, 3 db-columns, 1 pg-readonly.
const REPLAY: Array<{ tool: string; input: unknown }> = [
	{ tool: "read", input: { path: "skill://research" } },
	{ tool: "bash", input: { command: "cogain-lsp symbols WorkItem" } },
	{ tool: "grep", input: { pattern: "WorkItem", path: "backend" } },
	{ tool: "bash", input: { command: 'rg -n "WorkItem" backend/src' } },
	{ tool: "read", input: { path: "backend/src/Svc.cs:100-150" } },
	{ tool: "read", input: { path: "backend/src/Svc.cs:150-200" } },
	{ tool: "read", input: { path: "backend/src/Svc.cs:200-250" } },
	{ tool: "read", input: { path: "backend/src/Svc.cs:250-300" } },
	{ tool: "read", input: { path: "backend/src/Svc.cs:300-350" } },
	{ tool: "read", input: { path: "backend/src/Enums.cs" } },
	{ tool: "read", input: { path: "backend/src/WorkItem.cs" } },
	{ tool: "bash", input: { command: "cogain-fast run db columns --table work_item" } },
	{ tool: "bash", input: { command: "cogain-fast run db columns --table work_item_line" } },
	{ tool: "bash", input: { command: "cogain-fast run db columns --table work_item_step" } },
	{ tool: "bash", input: { command: 'cogain-fast pg-readonly query "select 1"' } },
];

test("replay 15 lượt Main: nhắc ở lượt 6 và chặn lượt 10 khi chưa giao subagent", () => {
	const root = makeRoot();
	try {
		const h = hooks();
		const ctx = ctxOf(root, "main", "main", randomUUID());
		let blockedAt = 0;
		let blockReason = "";
		let nudgeAt = 0;
		REPLAY.forEach((step, i) => {
			const n = i + 1;
			const verdict = h.call(step.tool, step.input, ctx);
			if (verdict?.block && !blockedAt) {
				blockedAt = n;
				blockReason = String(verdict.reason);
				return;
			}
			const out = h.result(step.tool, step.input, ctx);
			if (/\[main-search-nudge\]/.test(String(out?.additionalContext)) && !nudgeAt) nudgeAt = n;
		});
		console.log(`[replay-main] nhắc tại lượt=${nudgeAt || "không"} chặn tại lượt=${blockedAt || "không"}`);
		assert.equal(nudgeAt, 6, "phải nhắc đúng ở lượt đọc thứ 6");
		assert.equal(blockedAt, 10, "phải chặn đúng lượt đọc thứ 10");
		assert.match(blockReason, /scout/);
		assert.match(blockReason, /researcher/);
		assert.match(blockReason, /architect/);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("chuỗi hợp lệ ngắn (skill, context, 2 đọc, 1 task) không bị chặn hay nhắc", () => {
	const root = makeRoot();
	try {
		const h = hooks();
		const ctx = ctxOf(root, "main", "main", randomUUID());
		const steps: Array<{ tool: string; input: unknown }> = [
			{ tool: "read", input: { path: "skill://research" } },
			{ tool: "bash", input: { command: "cogain-lsp symbols WorkItem" } },
			{ tool: "read", input: { path: "backend/src/WorkItem.cs" } },
			{ tool: "read", input: { path: "backend/src/Svc.cs:1-40" } },
			{ tool: "task", input: { agent: "researcher", task: "audit" } },
		];
		for (const s of steps) {
			assert.notEqual(h.call(s.tool, s.input, ctx)?.block, true, `${s.tool} không được bị chặn`);
			assert.doesNotMatch(String(h.result(s.tool, s.input, ctx)?.additionalContext), /\[main-search-nudge\]/);
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("subagent researcher đọc 15 lượt không bị đếm theo ngưỡng Main", () => {
	const root = makeRoot();
	try {
		const h = hooks();
		const ctx = ctxOf(root, "sub", "researcher", randomUUID());
		for (const s of REPLAY) {
			assert.notEqual(h.call(s.tool, s.input, ctx)?.block, true);
			assert.doesNotMatch(String(h.result(s.tool, s.input, ctx)?.additionalContext), /\[main-search-nudge\]/);
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("task của Main đặt lại bộ đếm; người dùng mở yêu cầu mới cũng đặt lại", () => {
	const root = makeRoot();
	try {
		const h = hooks();
		const ctx = ctxOf(root, "main", "main", randomUUID());
		for (let i = 0; i < 9; i++) h.call("read", { path: `backend/src/a${i}.cs` }, ctx);
		assert.equal(h.call("task", { agent: "researcher", task: "audit" }, ctx)?.block, undefined);
		for (let i = 0; i < 9; i++) assert.notEqual(h.call("read", { path: `backend/src/b${i}.cs` }, ctx)?.block, true);
		h.beforeStart("yêu cầu mới", ctx);
		assert.notEqual(h.call("read", { path: "backend/src/c.cs" }, ctx)?.block, true, "yêu cầu mới phải reset bộ đếm");
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});
