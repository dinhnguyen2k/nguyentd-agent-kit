import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

type DispatchHookAPI = {
	on(event: "tool_call", handler: (event: { toolName: string; input: unknown }, ctx: { cwd: string }) => { block: true; reason: string } | { input: unknown } | undefined): void;
};
const WRITERS: Record<string, true> = {
	"backend-specialist": true,
	"frontend-specialist": true,
	"test-author": true,
};
type Assignment = { agent?: string; task?: string };
type TaskInput = Assignment & { tasks?: Assignment[] };
type WriteInput = { path?: unknown; content?: unknown };

const COGAIN_FAST_BIN = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");

function findRepoRoot(start: string): string | null {
	for (let dir = resolve(start); ; dir = dirname(dir)) {
		if (existsSync(join(dir, ".agent", "contracts", "agent-registry.json"))) return dir;
		if (dirname(dir) === dir) return null;
	}
}

function callOmpDispatch(root: string, payload: Record<string, unknown>): { block?: boolean; reason?: string } | null {
	try {
		const useBin = existsSync(COGAIN_FAST_BIN);
		const cmd = useBin ? COGAIN_FAST_BIN : "bash";
		const args = useBin
			? ["hook", "omp-dispatch"]
			: [join(root, ".agent", "scripts", "cogain-fast.sh"), "hook", "omp-dispatch"];
		const res = spawnSync(cmd, args, {
			input: JSON.stringify(payload),
			encoding: "utf8",
			timeout: 10000,
		});
		if (res.error || res.status !== 0) return null;
		const out = (res.stdout ?? "").trim();
		if (!out) return null;
		const parsed = JSON.parse(out);
		return parsed && typeof parsed === "object" ? (parsed as { block?: boolean; reason?: string }) : null;
	} catch {
		return null;
	}
}

/** Chặn giao lane viết code khi brief thiếu recipe có evidence hoặc lệch TASK. */
export default function dispatchContract(pi: DispatchHookAPI): void {
	pi.on("tool_call", (event, ctx) => {
		if (event.toolName === "task") {
			try {
				const input = event.input as TaskInput;
				const items = Array.isArray(input.tasks) ? input.tasks : [input];
				const writers = items.filter(item => typeof item.agent === "string" && WRITERS[item.agent] === true);
				if (!writers.length) return;
				const root = findRepoRoot(ctx.cwd);
				if (!root) return;
				for (const item of writers) {
					if (typeof item.task !== "string") {
						return { block: true, reason: "[dispatch-contract] Lane viết code cần brief tự chứa trong tasks[].task." };
					}
				}
				const decision = callOmpDispatch(root, { cwd: ctx.cwd, input });
				if (decision?.block === true && typeof decision.reason === "string" && decision.reason.length > 0) {
					return { block: true, reason: decision.reason };
				}
			} catch {
				// Fail-open khi lỗi nội bộ hook.
			}
			return undefined;
		}
		if (event.toolName === "write") {
			try {
				const input = event.input as WriteInput | null | undefined;
				if (!input || typeof input.path !== "string" || typeof input.content !== "string") return;
				if (!/^agent:\/\/[^\s/]+$/.test(input.path)) return;
				const hasContract = /contract_(?:ref|version):/m.test(input.content) || /```(?:json[ \t]+)?dispatch-contract[ \t]*/m.test(input.content);
				if (!hasContract) return;
				const root = findRepoRoot(ctx.cwd);
				if (!root) return;
				const decision = callOmpDispatch(root, {
					cwd: ctx.cwd,
					input: { agent: "backend-specialist", task: input.content },
				});
				if (decision?.block === true && typeof decision.reason === "string" && decision.reason.length > 0) {
					return { block: true, reason: decision.reason };
				}
			} catch {
				// Fail-open khi lỗi nội bộ hook.
			}
			return undefined;
		}
		return undefined;
	});
}
