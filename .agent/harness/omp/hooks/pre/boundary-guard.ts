/**
 * Nối OMP `tool_call` vào `cogain-fast hook omp-guard` (fail-open khi lỗi).
 * Luật nằm ở `.agent/contracts/agent-registry.json`; file này dịch tool call của OMP
 * sang payload chuẩn rồi đọc quyết định từ binary Rust dùng chung.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";

type GuardCheck = {
	tool_name: "Bash" | "Write" | "Read" | "Eval";
	tool_input: { command?: string; code?: string; file_path?: string; path?: string; glob?: string; new_content?: string };
};

const REGISTRY_REL = join(".agent", "contracts", "agent-registry.json");
const COGAIN_FAST_BIN = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
const URL_SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i;
const EDIT_PATH_PATTERNS = [
	/^\[([^\]#\n]+)#[0-9A-Fa-f]{4}\]/gm,
	/^MV\s+"?([^"\n]+?)"?\s*$/gm,
	/^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$/gm,
	/^\*\*\* Move to:\s*(.+)$/gm,
	/^\+\+\+ b\/(.+)$/gm,
];
const EVAL_WRITE_PATTERNS = [
	/\bwrite\(\s*["'`]([^"'`]+)["'`]/g,
	/\bBun\.write\(\s*["'`]([^"'`]+)["'`]/g,
	/\bwriteFileSync\(\s*["'`]([^"'`]+)["'`]/g,
	/\bopen\(\s*["']([^"']+)["']\s*,\s*["'][wax]/g,
	/\bPath\(\s*["']([^"']+)["']\s*\)\.write_(?:text|bytes)\(/g,
];
const EVAL_SPAWNS_PROCESS = /\bsh\(|\bsubprocess\b|\bos\.system\b|\bBun\.\$|\$`|\bspawn(?:Sync)?\(|\bexec(?:Sync)?\(|\btool\.bash\b/;
const SUB_EVAL_ESCAPE_HATCH = /\bsh\(|\bBun\.\$|\$`|\bsubprocess\b|\bchild_process\b|\bos\.(?:system|popen|exec\w*|spawn\w*)\b|(?<![\w.$])(?:spawn|exec|execFile|fork)(?:Sync)?\(|\bBun\.write\(|\b(?:writeFileSync|appendFileSync)\(|\bopen\([^)]*,\s*["'][wax]|\bPath\([^)]*\)\.write_(?:text|bytes)\(|\.write_(?:text|bytes)\(|(?<![\w.$])write\(/;
const MCP_FS_WRITE = /^mcp_+filesystem_+(write_file|append_file|edit_file|move_file|create_directory)$/;

function findRepoRoot(start: string): string | null {
	for (let dir = resolve(start); ; dir = dirname(dir)) {
		if (existsSync(join(dir, REGISTRY_REL))) return dir;
		if (dirname(dir) === dir) return null;
	}
}

function cleanPathToken(raw: string): string {
	return raw.trim().replace(/^["']|["']$/g, "");
}

function splitApplyPatchIntoFileChecks(patchText: string): GuardCheck[] {
	if (typeof patchText !== "string" || !patchText.trim()) return [];
	const lines = patchText.replace(/\r\n/g, "\n").split("\n");
	const checks: GuardCheck[] = [];

	const hasV4A = lines.some(l => /^\*\*\* (?:Add|Update|Delete) File:\s*\S/.test(l));
	if (hasV4A) {
		let current: { op: string; path: string; moveTo: string | null; added: string[]; removed: string[] } | null = null;
		const flushV4A = () => {
			if (!current) return;
			const toolName = current.op === "Update" ? "Edit" : "Write";
			if (current.moveTo && current.moveTo !== current.path) {
				checks.push({ tool_name: "Write", tool_input: { file_path: current.path, new_content: "" } });
				checks.push({ tool_name: "Write", tool_input: { file_path: current.moveTo, new_content: current.added.join("\n") } });
			} else if (toolName === "Edit") {
				checks.push({
					tool_name: "Edit",
					tool_input: { file_path: current.path, old_content: current.removed.join("\n"), new_content: current.added.join("\n") },
				});
			} else {
				checks.push({ tool_name: "Write", tool_input: { file_path: current.path, new_content: current.added.join("\n") } });
			}
			current = null;
		};
		for (const line of lines) {
			const fileMatch = line.match(/^\*\*\* (Add|Update|Delete) File:\s*(.+)$/);
			if (fileMatch) {
				flushV4A();
				const op = fileMatch[1];
				const filePath = cleanPathToken(fileMatch[2]);
				if (filePath && !URL_SCHEME.test(filePath)) {
					current = { op, path: filePath, moveTo: null, added: [], removed: [] };
				}
				continue;
			}
			const moveMatch = line.match(/^\*\*\* Move to:\s*(.+)$/);
			if (moveMatch && current) {
				const dest = cleanPathToken(moveMatch[1]);
				if (dest && !URL_SCHEME.test(dest)) current.moveTo = dest;
				continue;
			}
			if (line === "*** End Patch") {
				flushV4A();
				continue;
			}
			if (line === "*** End of File" || line === "*** Begin Patch") continue;
			if (current && line.startsWith("+") && !/^\+\+\+\s/.test(line)) {
				current.added.push(line.slice(1));
			} else if (current && line.startsWith("-") && !/^---\s/.test(line)) {
				current.removed.push(line.slice(1));
			}
		}
		flushV4A();
		return checks;
	}

	let uniPath: string | null = null;
	let uniAdded: string[] = [];
	const flushUni = () => {
		if (uniPath) {
			checks.push({ tool_name: "Write", tool_input: { file_path: uniPath, new_content: uniAdded.join("\n") } });
		}
		uniPath = null;
		uniAdded = [];
	};
	for (const line of lines) {
		if (line.startsWith("+++ ")) {
			flushUni();
			const raw = cleanPathToken(line.slice(4)).replace(/^b\//, "");
			if (raw && raw !== "/dev/null" && !URL_SCHEME.test(raw)) uniPath = raw;
			continue;
		}
		if (uniPath && line.startsWith("+") && !/^\+\+\+\s/.test(line)) {
			uniAdded.push(line.slice(1));
		}
	}
	flushUni();
	return checks;
}

function callOmpGuard(root: string, payload: Record<string, unknown>): { block?: boolean; reason?: string } | null {
	try {
		const useBin = existsSync(COGAIN_FAST_BIN);
		const cmd = useBin ? COGAIN_FAST_BIN : "bash";
		const args = useBin
			? ["hook", "omp-guard"]
			: [join(root, ".agent", "scripts", "cogain-fast.sh"), "hook", "omp-guard"];
		const res = spawnSync(cmd, args, {
			input: JSON.stringify(payload),
			encoding: "utf8",
			timeout: 10000,
		});
		if (res.error || res.status !== 0) return null;
		const out = (res.stdout ?? "").trim();
		if (!out) return {};
		const parsed = JSON.parse(out);
		return parsed && typeof parsed === "object" ? (parsed as { block?: boolean; reason?: string }) : null;
	} catch {
		return null;
	}
}

function str(value: unknown): string | null {
	return typeof value === "string" && value.length > 0 ? value : null;
}

function argPaths(args: Record<string, unknown>): string[] {
	const single = ["path", "file_path", "source", "destination"].map(k => str(args[k]));
	const many = Array.isArray(args.paths) ? args.paths.map(str) : [];
	return [...single, ...many].filter((p): p is string => p !== null);
}

function parseJson(text: unknown): Record<string, unknown> {
	try {
		const value = JSON.parse(String(text ?? ""));
		return value && typeof value === "object" ? (value as Record<string, unknown>) : {};
	} catch {
		return {};
	}
}

function lspMutation(device: string, args: Record<string, unknown>): { mutates: boolean; files: string[] } {
	const action = str(args.action);
	const isRenameDevice = device !== "lsp";
	const mutates = isRenameDevice || action === "rename" || action === "rename_file" || action === "request" || (action === "code_actions" && args.apply === true);
	const file = isRenameDevice ? str(args.file_path) ?? str(args.file) ?? str(args.path) : str(args.file);
	return { mutates, files: mutates && file ? [file, ...(device === "lsp" && action === "rename_file" && str(args.new_name) ? [str(args.new_name)!] : [])] : [] };
}

function subBlockReason(toolName: string, input: Record<string, unknown>): string | null {
	if (toolName === "eval" && SUB_EVAL_ESCAPE_HATCH.test(str(input.code) ?? "")) {
		return "Trong eval của subagent chỉ được chạy lệnh/ghi tệp qua tool.bash, tool.edit, tool.write (đi qua guard với giá trị lúc chạy); không dùng sh(), Bun.$, $`...`, subprocess, os.system, spawn/exec, Bun.write, writeFileSync/appendFileSync, open(...,'w'), Path.write_*, write() của prelude.";
	}
	if (toolName !== "write") return null;
	const device = str(input.path)?.match(/^xd:\/\/([\w-]+)/)?.[1];
	if (device === "debug") return "Subagent không được gắn vào hoặc khởi chạy tiến trình qua debugger.";
	if (device === "lsp" || device === "mcp__lsp_rename_symbol" || device === "mcp__lsp_rename_symbol_strict") {
		const { mutates, files } = lspMutation(device, parseJson(input.content));
		if (mutates && files.length === 0) return "Thiếu đối số tệp đích cho thao tác có thể sửa tệp qua thiết bị LSP.";
	}
	return null;
}

function extractPatchAddedContent(input: Record<string, unknown>, fullText: string): string | null {
	const direct =
		str(input.newText) ??
		str(input.new_string) ??
		str(input.content) ??
		(Array.isArray(input.edits)
			? input.edits.map(e => str((e as Record<string, unknown> | null)?.new_string) ?? str((e as Record<string, unknown> | null)?.newText) ?? "").join("\n") || null
			: null);
	if (direct) return direct;
	const added = fullText
		.split("\n")
		.filter(line => line.startsWith("+") && !line.startsWith("+++ "))
		.map(line => line.slice(1))
		.join("\n");
	return added || null;
}

function writes(paths: string[], newContent?: string | null): GuardCheck[] {
	return [...new Set(paths)]
		.filter(p => !URL_SCHEME.test(p))
		.map(p => ({ tool_name: "Write", tool_input: { file_path: p, ...(newContent ? { new_content: newContent } : {}) } }));
}

function toChecks(toolName: string, input: Record<string, unknown>, isSub: boolean): GuardCheck[] {
	if (
		toolName === "read" ||
		toolName === "grep" ||
		toolName === "glob" ||
		toolName === "ast_grep" ||
		/^mcp_+filesystem_+read/.test(toolName)
	) {
		return [{ tool_name: "Read", tool_input: input }];
	}
	if (toolName === "bash") {
		const command = str(input.command);
		return command ? [{ tool_name: "Bash", tool_input: { command } }] : [];
	}
	if (toolName === "edit" || toolName === "apply_patch") {
		const text = Object.values(input).filter((v): v is string => typeof v === "string").join("\n");
		const patchChecks = splitApplyPatchIntoFileChecks(text) as GuardCheck[];
		if (patchChecks.length > 0) {
			const covered = new Set(patchChecks.map(c => c.tool_input.file_path).filter((p): p is string => Boolean(p)));
			const extraPaths = argPaths(input).filter(p => !covered.has(p));
			return [...patchChecks, ...writes(extraPaths)];
		}
		const found = EDIT_PATH_PATTERNS.flatMap(p => [...text.matchAll(p)].map(m => m[1].trim()));
		const newContent = extractPatchAddedContent(input, text);
		return writes([...found, ...argPaths(input)], newContent);
	}
	if (toolName === "write") {
		const path = str(input.path);
		if (!path) return [];
		const device = path.match(/^xd:\/\/([\w-]+)/)?.[1];
		if (!device) return writes([path], str(input.content));
		if (isSub && (device === "lsp" || device === "mcp__lsp_rename_symbol" || device === "mcp__lsp_rename_symbol_strict")) {
			const { mutates, files } = lspMutation(device, parseJson(input.content));
			return mutates ? writes(files) : [];
		}
		if (device === "ast_edit" || MCP_FS_WRITE.test(device)) {
			const mcpArgs = parseJson(input.content);
			return writes(argPaths(mcpArgs), str(mcpArgs.content) ?? str(mcpArgs.newText) ?? str(mcpArgs.new_string));
		}
		return [];
	}
	if (toolName === "ast_edit" || MCP_FS_WRITE.test(toolName)) {
		return writes(argPaths(input), str(input.content) ?? str(input.newText) ?? str(input.new_string));
	}
	if (toolName === "eval") {
		const code = str(input.code);
		if (!code) return [];
		const checks: GuardCheck[] = [{ tool_name: "Eval", tool_input: { code } }, ...writes(EVAL_WRITE_PATTERNS.flatMap(p => [...code.matchAll(p)].map(m => m[1].trim())))];
		if (EVAL_SPAWNS_PROCESS.test(code)) checks.push({ tool_name: "Bash", tool_input: { command: code.replace(/["'`]/g, " ") } });
		return checks;
	}
	return [];
}

function extractTextFromMsgContent(content: unknown): string {
	if (typeof content === "string") return content;
	if (Array.isArray(content)) {
		return content
			.filter(b => b && typeof b === "object" && typeof (b as { text?: unknown }).text === "string")
			.map(b => String((b as { text: string }).text))
			.join("\n");
	}
	return "";
}

function parseAllowedPathsFromContractText(root: string, text: string): string[] | null {
	if (!text) return null;
	try {
		const refMatch = text.match(/^contract_ref:[ \t]*(\S+)[ \t]*$/m);
		if (refMatch) {
			const abs = resolve(root, refMatch[1]);
			if (!existsSync(abs)) return null;
			const doc = readFileSync(abs, "utf8");
			const fenceMatch = doc.match(/```json[^\n]*\n([\s\S]*?)```/);
			if (!fenceMatch) return null;
			const parsed = JSON.parse(fenceMatch[1]) as { allowed_paths?: unknown; scope_files?: unknown };
			const raw = Array.isArray(parsed.allowed_paths) ? parsed.allowed_paths : Array.isArray(parsed.scope_files) ? parsed.scope_files : null;
			if (!raw) return null;
			return raw.filter((x): x is string => typeof x === "string" && x.trim().length > 0).map(x => x.trim());
		}
		const inlineMatch = text.match(/```(?:json[ \t]+)?dispatch-contract[ \t]*\n([\s\S]*?)```/m);
		if (inlineMatch) {
			const parsed = JSON.parse(inlineMatch[1]) as { allowed_paths?: unknown; scope_files?: unknown };
			const raw = Array.isArray(parsed.allowed_paths) ? parsed.allowed_paths : Array.isArray(parsed.scope_files) ? parsed.scope_files : null;
			if (!raw) return null;
			return raw.filter((x): x is string => typeof x === "string" && x.trim().length > 0).map(x => x.trim());
		}
	} catch {
		return null;
	}
	return null;
}

function extractSliceAllowedPaths(root: string, ctx: unknown): string[] {
	try {
		const sm = (ctx as { sessionManager?: { getBranch?: () => Array<Record<string, unknown>> } } | null)?.sessionManager;
		const branch = typeof sm?.getBranch === "function" ? sm.getBranch() : [];
		let latest: string[] = [];
		for (const entry of branch) {
			if (!entry || typeof entry !== "object") continue;
			let msgText = "";
			if (entry.type === "message") {
				const msg = entry.message as { role?: unknown; content?: unknown } | undefined;
				if (msg?.role === "user") msgText = extractTextFromMsgContent(msg.content);
			} else if (entry.type === "custom_message" && entry.customType === "irc:incoming") {
				const det = entry.details as { fromParent?: unknown; message?: unknown } | undefined;
				if (det?.fromParent === true && typeof det.message === "string") msgText = det.message;
			}
			const found = parseAllowedPathsFromContractText(root, msgText);
			if (found !== null) latest = found;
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
			const blockReason = isSub ? subBlockReason(event.toolName, input) : null;
			if (blockReason) return { block: true, reason: `[boundary-guard] ${blockReason}` };
			const checks = toChecks(event.toolName, input, isSub).map(c =>
				c.tool_input.file_path && !isAbsolute(c.tool_input.file_path)
					? { ...c, tool_input: { ...c.tool_input, file_path: resolve(ctx.cwd, c.tool_input.file_path) } }
					: c,
			);
			const isSubLsp = isSub && /^(?:lsp|mcp_+lsp|find_|rename_symbol|get_|prepare_call_hierarchy)/i.test(event.toolName);
			if (checks.length === 0 && !isSubLsp) return;
			const agentName = isPanel ? "reviewer" : isSub ? ctx.agent?.name : undefined;
			const scopedWriter =
				isSub && (agentName === "frontend-specialist" || agentName === "backend-specialist" || agentName === "test-author");
			const sliceAllowedPaths =
				scopedWriter && checks.some(c => c.tool_name === "Write" || c.tool_name === "Edit")
					? extractSliceAllowedPaths(root, ctx)
					: [];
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
				return {
					block: true,
					reason: "[boundary-guard] Panel mode fail-closed: không gọi được cogain-fast hook omp-guard.",
				};
			}
			if (decision?.block === true && typeof decision.reason === "string" && decision.reason.length > 0) {
				return { block: true, reason: decision.reason };
			}
		} catch {
			if (process.env.COGAIN_PANEL_MODE === "1") {
				return {
					block: true,
					reason: "[boundary-guard] Panel mode fail-closed: lỗi nội bộ khi kiểm tra ranh giới.",
				};
			}
			// Fail-open có chủ đích cho phiên thường, khớp `fail_mode: open-on-crash` trong agent-registry.json.
		}
		return undefined;
	});
}
