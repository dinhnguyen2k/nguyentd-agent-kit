/**
 * Adapter mỏng nối OMP `tool_call` vào `cogain-fast hook omp-guard` (Rust).
 * Luật nằm ở `.agent/contracts/agent-registry.json`; panel mode fail-closed, phiên thường fail-open khi crash.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

type GuardCheck = {
	tool_name: "Bash" | "Write" | "Edit" | "Read" | "Eval";
	tool_input: Record<string, unknown>;
};

const REGISTRY_REL = join(".agent", "contracts", "agent-registry.json");
const COGAIN_FAST_BIN = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
const URL_SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i;
const SUB_EVAL_ESCAPE = /\bsh\(|\bBun\.\$|\$`|\bsubprocess\b|\bchild_process\b|\bos\.(?:system|popen|exec\w*|spawn\w*)\b|(?<![\w.$])(?:spawn|exec|execFile|fork)(?:Sync)?\(|\bBun\.write\(|\b(?:writeFileSync|appendFileSync)\(|\bopen\([^)]*,\s*["'][wax]|\bPath\([^)]*\)\.write_(?:text|bytes)\(/;

function findRepoRoot(start: string): string | null {
	for (let dir = resolve(start); ; dir = dirname(dir)) {
		if (existsSync(join(dir, REGISTRY_REL))) return dir;
		if (dirname(dir) === dir) return null;
	}
}

type GuardDecision = { block?: boolean; reason?: string; systemMessage?: string };

function callOmpGuard(root: string, payload: Record<string, unknown>): GuardDecision | null {
	try {
		const useBin = existsSync(COGAIN_FAST_BIN);
		const cmd = useBin ? COGAIN_FAST_BIN : "bash";
		const args = useBin ? ["hook", "omp-guard"] : [join(root, ".agent", "scripts", "cogain-fast.sh"), "hook", "omp-guard"];
		const res = spawnSync(cmd, args, { input: JSON.stringify(payload), encoding: "utf8", timeout: 10000 });
		if (res.error || res.status !== 0) return null;
		const out = (res.stdout ?? "").trim();
		if (!out) return {};
		const parsed = JSON.parse(out);
		return parsed && typeof parsed === "object" ? (parsed as GuardDecision) : null;
	} catch {
		return null;
	}
}

function extractPatchChecks(text: string, fallbackPaths: string[]): GuardCheck[] {
	const checks: GuardCheck[] = [];
	let curPath: string | null = null;
	let added: string[] = [];
	const flush = () => {
		if (curPath && !URL_SCHEME.test(curPath)) {
			checks.push({ tool_name: "Write", tool_input: { file_path: curPath, new_content: added.join("\n") } });
		}
		curPath = null;
		added = [];
	};
	for (const line of text.replace(/\r\n/g, "\n").split("\n")) {
		const m = line.match(/^(?:\*\*\* (?:Add|Update|Delete) File:|\*\*\* Move to:|\+\+\+ b\/)\s*(.+)$/);
		if (m) {
			flush();
			curPath = m[1].trim().replace(/^["']|["']$/g, "");
			continue;
		}
		if (curPath && line.startsWith("+") && !line.startsWith("+++ ")) added.push(line.slice(1));
	}
	flush();
	for (const p of fallbackPaths) {
		if (p && !URL_SCHEME.test(p) && !checks.some(c => c.tool_input.file_path === p)) {
			checks.push({ tool_name: "Write", tool_input: { file_path: p, new_content: added.join("\n") } });
		}
	}
	return checks;
}

function toChecks(toolName: string, input: Record<string, unknown>): GuardCheck[] {
	if (toolName === "read" || toolName === "grep" || toolName === "glob" || toolName === "ast_grep" || /^mcp_+filesystem_+read/.test(toolName)) {
		return [{ tool_name: "Read", tool_input: input }];
	}
	if (toolName === "bash") {
		return typeof input.command === "string" ? [{ tool_name: "Bash", tool_input: { command: input.command } }] : [];
	}
	if (toolName === "edit" || toolName === "apply_patch" || toolName === "write" || toolName === "ast_edit") {
		const paths = [input.path, input.file_path].filter((v): v is string => typeof v === "string" && !v.startsWith("xd://"));
		const text = Object.values(input).filter((v): v is string => typeof v === "string").join("\n");
		return extractPatchChecks(text, paths);
	}
	if (toolName === "eval" && typeof input.code === "string") {
		// Chỉ kiểm lệnh shell thật sự được chạy qua sh(...)/sh`...`; chuỗi, regex, comment trong mã eval không phải lệnh.
		const shellCalls = [...input.code.matchAll(/\bsh(?:\(\s*[fr]?(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`([^`]*)`)|`([^`]*)`)/g)]
			.map(m => m[1] ?? m[2] ?? m[3] ?? m[4] ?? "")
			.filter(cmd => cmd.trim().length > 0)
			.map(cmd => ({ tool_name: "Bash" as const, tool_input: { command: cmd } }));
		return [{ tool_name: "Eval", tool_input: { code: input.code } }, ...shellCalls];
	}
	return [];
}

function extractSliceAllowedPaths(root: string, ctx: unknown): string[] {
	try {
		const branch = (ctx as { sessionManager?: { getBranch?: () => Array<Record<string, unknown>> } })?.sessionManager?.getBranch?.() ?? [];
		let latest: string[] = [];
		for (const entry of branch) {
			const raw = JSON.stringify(entry ?? "");
			const refMatch = raw.match(/contract_ref:\s*([^\s"\\]+)/);
			if (refMatch && existsSync(resolve(root, refMatch[1]))) {
				const fence = readFileSync(resolve(root, refMatch[1]), "utf8").match(/```json[^\n]*\n([\s\S]*?)```/);
				if (fence) {
					const parsed = JSON.parse(fence[1]) as { allowed_paths?: string[] };
					if (Array.isArray(parsed.allowed_paths)) latest = parsed.allowed_paths;
				}
			}
		}
		return latest;
	} catch {
		return [];
	}
}

export default function boundaryGuard(pi: ExtensionAPI): void {
	pi.on("tool_call", async (event, ctx) => {
		try {
			const root = findRepoRoot(ctx.cwd);
			if (!root) return;
			const input = (event.input ?? {}) as Record<string, unknown>;
			const isPanel = process.env.COGAIN_PANEL_MODE === "1";
			const isSub = isPanel || (ctx.agent?.kind === "sub" && ctx.agent.name !== "sub");
			if (isSub && event.toolName === "eval" && SUB_EVAL_ESCAPE.test(String(input.code ?? ""))) {
				return { block: true, reason: "[boundary-guard] Subagent eval phải gọi qua tool.bash / tool.edit / tool.write." };
			}
			const checks = toChecks(event.toolName, input).map(c =>
				typeof c.tool_input.file_path === "string" && !isAbsolute(c.tool_input.file_path)
					? { ...c, tool_input: { ...c.tool_input, file_path: resolve(ctx.cwd, c.tool_input.file_path) } }
					: c,
			);
			if (checks.length === 0) return;
			const agentName = isPanel ? "reviewer" : isSub ? ctx.agent?.name : undefined;
			const sliceAllowedPaths = isSub && checks.some(c => c.tool_name === "Write" || c.tool_name === "Edit") ? extractSliceAllowedPaths(root, ctx) : [];
			const decision = callOmpGuard(root, {
				cwd: ctx.cwd,
				toolName: event.toolName,
				input,
				isSub,
				...(isPanel ? { panelMode: true } : {}),
				...(agentName ? { agentName } : {}),
				...(sliceAllowedPaths.length > 0 ? { sliceAllowedPaths } : {}),
				checks,
			});
			if (isPanel && decision === null) {
				return { block: true, reason: "[boundary-guard] Panel mode fail-closed: không gọi được cogain-fast hook omp-guard." };
			}
			if (decision?.block === true && typeof decision.reason === "string" && decision.reason.length > 0) {
				return { block: true, reason: decision.reason };
			}
			// warn_only: không chặn nhưng chuyển systemMessage sang workflow-context để gắn vào tool_result kế tiếp.
			if (typeof decision?.systemMessage === "string" && decision.systemMessage.trim()) {
				const g = globalThis as { __cogainGuardNotices?: string[] };
				(g.__cogainGuardNotices ??= []).push(decision.systemMessage.trim());
			}
		} catch {
			if (process.env.COGAIN_PANEL_MODE === "1") {
				return { block: true, reason: "[boundary-guard] Panel mode fail-closed: lỗi nội bộ khi kiểm tra ranh giới." };
			}
		}
		return undefined;
	});
}
