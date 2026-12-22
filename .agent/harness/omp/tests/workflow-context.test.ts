// Lớp nối OMP -> cogain-fast: handler tool_call thật + binary Rust thật, không mock.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import workflowContext from "../hooks/pre/workflow-context.ts";

// Binary được hook chọn lúc import: COGAIN_FAST_BIN hoặc bản đã cài.
const BIN = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");

type Handler = (event: { toolName: string; input: unknown }, ctx: unknown) => { block?: boolean; reason?: string } | undefined;

function toolCallHandler(): Handler {
	const handlers: Record<string, Handler> = {};
	workflowContext({
		on: (name: string, fn: Handler) => {
			handlers[name] = fn;
		},
	});
	return handlers.tool_call;
}

function makeRoot(): string {
	const root = mkdtempSync(join(tmpdir(), "omp-hook-link-"));
	mkdirSync(join(root, ".agent", "contracts"), { recursive: true });
	writeFileSync(join(root, ".agent", "contracts", "agent-registry.json"), "{}");
	return root;
}

function mainCtx(root: string, sessionId: string) {
	return {
		agent: { kind: "main", name: "main" },
		cwd: root,
		sessionManager: { getSessionId: () => sessionId, getSessionFile: () => undefined },
	};
}

test("omp tool_call chặn lần 3 ghi agent://<handle> qua binary cogain-fast thật", () => {
	assert.ok(existsSync(BIN), `thiếu binary cogain-fast tại ${BIN}; chạy .agent/scripts/ensure-rust-tools.sh`);
	const root = makeRoot();
	try {
		const onToolCall = toolCallHandler();
		const ctx = mainCtx(root, randomUUID());
		const write = (path: string) => onToolCall({ toolName: "write", input: { path, content: "fix" } }, ctx);
		assert.equal(write("agent://HroImpl"), undefined);
		assert.equal(write("agent://HroImpl"), undefined);
		const third = write("agent://HroImpl");
		assert.equal(third?.block, true);
		assert.match(String(third?.reason), /\[handle-retirement-cap\]/);
		assert.equal(write("agent://HroImpl/model"), undefined, "cấu hình /model không được tính vòng sửa");
		assert.equal(write("agent://123"), undefined, "pid không được tính vòng sửa");
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("omp tool_result của task báo BLOCKER môi trường trả [BLOCKER-ROUTE] qua binary thật", () => {
	const root = makeRoot();
	try {
		const handlers: Record<string, (event: unknown, ctx: unknown) => { additionalContext?: string } | undefined> = {};
		workflowContext({
			on: (name: string, fn: (event: unknown, ctx: unknown) => { additionalContext?: string } | undefined) => {
				handlers[name] = fn;
			},
		});
		const ctx = mainCtx(root, randomUUID());
		const out = handlers.tool_result(
			{
				toolName: "task",
				input: { agent: "tester", task: "ui-probe" },
				isError: false,
				content: [{ type: "text", text: "Backend chưa sẵn sàng (needs_build). BLOCKER: env-build | tried: ui-probe | owner: backend-specialist" }],
			},
			ctx,
		);
		assert.match(String(out?.additionalContext), /\[BLOCKER-ROUTE\]/);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("omp tool_call chặn lần 3 Task reviewer qua binary cogain-fast thật", () => {
	const root = makeRoot();
	try {
		const onToolCall = toolCallHandler();
		const ctx = mainCtx(root, randomUUID());
		const task = () => onToolCall({ toolName: "task", input: { agent: "reviewer", task: "audit" } }, ctx);
		assert.equal(task(), undefined);
		assert.equal(task(), undefined);
		assert.match(String(task()?.reason), /\[audit-loop-cap\]/);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});
