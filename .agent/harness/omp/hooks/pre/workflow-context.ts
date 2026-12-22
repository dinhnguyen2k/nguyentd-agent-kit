/**
 * Adapter mỏng nối vòng đời OMP (`before_agent_start`, `tool_call`, `tool_result`, `session.compacting`, `session_stop`)
 * sang engine Rust tất định `cogain-fast hook omp-lifecycle` & `omp-dispatch`.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";

const REGISTRY_REL = join(".agent", "contracts", "agent-registry.json");
const COGAIN_FAST_BIN = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
/** Tool dò của Main đếm liên tiếp (nhắc 6, chặn 10); Rust quyết định bash kiểm tra không đếm. Architect không có cổng dò. */
const MAIN_GATED_TOOLS: Record<string, true> = { read: true, grep: true, glob: true, ast_grep: true, eval: true, bash: true };
const LIFECYCLE_MARKER = "<!-- cogain-workflow-lifecycle -->";
const LIFECYCLE_BLOCK = `${LIFECYCLE_MARKER}
[Quy tắc Vận hành & Chuyển hóa Tất định]
- NGÔN NGỮ BẮT BUỘC (AI_RULES.md §7): Trả lời người dùng 100% Tiếng Việt có dấu đầy đủ, kết luận & số liệu trước.
- Chuyển hóa thay vòng lặp: ưu tiên chạy \`cogain-lsp symbols\`, \`cogain-fast xform\`, \`cogain-fast contract-gen\`, \`cogain-fast verify\` (hoặc 5 động từ \`context\`/\`check\`/\`run\`/\`edit-safe\`/\`ship\`) thay cho các vòng đọc/audit thủ công; tra cứu vị trí dùng \`lookup <target>\`, test C# dùng \`test-be <Project> --filter <expr> --no-build\`; \`lookup\` không trả nội dung mã nên đọc mã bằng tool \`read\`, không gom rg/grep/find/đọc tệp vào \`eval\`; tối đa 2 vòng gửi sửa tiếp trên 1 handle.`;

function findRepoRoot(start: string): string | null {
	for (let dir = resolve(start); ; dir = dirname(dir)) {
		if (existsSync(join(dir, REGISTRY_REL))) return dir;
		if (dirname(dir) === dir) return null;
	}
}

function callRustHook<T>(root: string, subhook: "omp-lifecycle" | "omp-dispatch", payload: Record<string, unknown>): T | null {
	try {
		const useBin = existsSync(COGAIN_FAST_BIN);
		const cmd = useBin ? COGAIN_FAST_BIN : "bash";
		const args = useBin ? ["hook", subhook] : [join(root, ".agent", "scripts", "cogain-fast.sh"), "hook", subhook];
		const res = spawnSync(cmd, args, { input: JSON.stringify(payload), encoding: "utf8", timeout: 10000 });
		if (res.error || res.status !== 0) return null;
		const out = (res.stdout ?? "").trim();
		return out ? (JSON.parse(out) as T) : null;
	} catch {
		return null;
	}
}

/** Ghép text block của kết quả `task`; cắt để không đẩy cả báo cáo subagent dài qua stdin của Rust. */
function taskOutputText(content: unknown): string {
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const c of content) {
		if (c && typeof c === "object" && "type" in c && c.type === "text" && "text" in c && typeof c.text === "string") parts.push(c.text);
	}
	return parts.join("\n").slice(0, 20000);
}

function shouldRunToolResultHook(toolName: string, input: unknown): boolean {
	if (toolName === "edit" || toolName === "apply_patch" || toolName === "ast_edit" || toolName === "task" || /^mcp_+filesystem_+/i.test(toolName)) return true;
	// Tìm kiếm thô qua tool grep/glob/eval cũng phải tới Rust để bộ đếm [KIT-ACCEL] hoạt động như AGY.
	if (toolName === "grep" || toolName === "glob" || toolName === "eval") return true;
	if (toolName === "bash") {
		const cmd = typeof (input as { command?: unknown } | null)?.command === "string" ? String((input as { command: string }).command) : "";
		return /^\s*(?:rg|grep|egrep|fgrep|find|fd)\b|cogain-lsp\s+check|lsp-cli\s+check|fast-check\.sh|fast-build\.sh|dotnet\s+(?:build|test)\b|vitest\b|ci-parity\.sh|cogain-fast(?:\.sh)?\s+(?:check|test-be|build-be|check-fe|context|check-i18n|verify|validate-system|gitlab-mr\s+(?:verify-gate|submit))\b|(?:bash|sh)\s+-n\b|(?:node|bun)\s+(?:--[A-Za-z0-9_=-]+\s+)*(?:-e|--eval)\b|python3?\s+-c\b|cargo\s+(?:test|build|check)\b/.test(cmd);
	}
	if (toolName === "write") {
		const p = typeof (input as { path?: unknown } | null)?.path === "string" ? String((input as { path: string }).path) : "";
		return Boolean(p && !/^[a-z][a-z0-9+.-]*:\/\//i.test(p));
	}
	return false;
}

function extractText(msg: unknown): string {
	if (typeof msg === "string") return msg;
	if (Array.isArray(msg)) return msg.map(extractText).join("\n");
	if (msg && typeof msg === "object") {
		if (typeof (msg as { text?: unknown }).text === "string") return (msg as { text: string }).text;
		if ("content" in (msg as Record<string, unknown>)) return extractText((msg as { content: unknown }).content);
	}
	return "";
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export default function workflowContext(pi: any): void {
	if (process.env.COGAIN_PANEL_MODE === "1") return;
	let openTodoCount = 0;
	let askWarned = false;
	let subBriefed = false;

	const searchPressureBlock = (ctx: { cwd: string }, agentName: "main", event: { toolName: string; input?: unknown }): { block: true; reason: string } | undefined => {
		const root = findRepoRoot(ctx.cwd);
		if (!root) return undefined;
		const gate = callRustHook<{ block?: boolean; reason?: string }>(root, "omp-lifecycle", {
			op: "search_pressure_gate",
			cwd: ctx.cwd,
			sessionId: sessionIdOf(ctx),
			agentName,
			toolName: event.toolName,
			input: event.input ?? {},
		});
		return gate?.block && gate.reason ? { block: true, reason: gate.reason } : undefined;
	};

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	pi.on("before_agent_start", (event: any, ctx: any) => {
		if (ctx.agent?.name === "advisor") return;
		let warning = "";
		let turnNotices: string[] = [];
		let autoBrief = "";
		if (ctx.agent?.kind === "main" && event.reason !== "revive" && typeof event.prompt === "string" && event.prompt.trim()) {
			askWarned = false;
			const root = findRepoRoot(ctx.cwd);
			if (root) {
				const res = callRustHook<{ concurrentWarning?: string; notices?: string[] }>(root, "omp-lifecycle", {
					op: "reset_turn",
					cwd: ctx.cwd,
					sessionId: ctx.sessionManager?.getSessionId?.() || "omp-main",
					userPrompt: event.prompt,
				});
				if (res?.concurrentWarning) warning = res.concurrentWarning.trim();
				if (Array.isArray(res?.notices)) turnNotices = res.notices.map(s => String(s).trim()).filter(Boolean);
			}
		} else if (ctx.agent?.kind === "sub" && event.reason !== "revive" && !subBriefed && typeof event.prompt === "string" && event.prompt.trim()) {
			subBriefed = true;
			const root = findRepoRoot(ctx.cwd);
			if (root) {
				let contractText = "";
				try {
					const localMatch = event.prompt.match(/local:\/\/([A-Za-z0-9_./-]+)/);
					const sessFile = ctx.sessionManager?.getSessionFile?.();
					if (localMatch && typeof sessFile === "string" && sessFile) {
						const cand = join(dirname(sessFile), "local", localMatch[1]);
						if (existsSync(cand)) contractText = readFileSync(cand, "utf8").slice(0, 16384);
					}
				} catch { /* ignore */ }
				const res = callRustHook<{ briefing?: string }>(root, "omp-lifecycle", {
					op: "subagent_brief",
					cwd: ctx.cwd,
					sessionId: ctx.sessionManager?.getSessionId?.() || "omp-sub",
					agentName: ctx.agent?.name ?? "",
					prompt: event.prompt,
					...(contractText ? { contractText } : {}),
				});
				if (res?.briefing) autoBrief = res.briefing.trim();
			}
		}
		if (event.reason === "revive") return;
		const hasMarker = Array.isArray(event.systemPrompt) && event.systemPrompt.some((b: unknown) => typeof b === "string" && b.includes(LIFECYCLE_MARKER));
		const extra = [...(hasMarker ? [] : [LIFECYCLE_BLOCK]), ...(warning ? [warning] : []), ...turnNotices, ...(autoBrief ? [autoBrief] : [])];
		return extra.length > 0 ? { systemPrompt: [...(event.systemPrompt ?? []), ...extra] } : undefined;
	});

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	pi.on("tool_call", (event: any, ctx: any) => {
		try {
			if (ctx.agent?.kind !== "main" || ctx.agent?.name === "advisor") return;
			const input = (event.input ?? {}) as Record<string, unknown>;
			if (MAIN_GATED_TOOLS[event.toolName] === true || event.toolName === "task") {
				const pressure = searchPressureBlock(ctx, "main", event);
				if (pressure) return pressure;
			}
			if (event.toolName === "ask" && !askWarned) {
				if (Array.isArray(input.questions) && input.questions.length > 3) {
					askWarned = true;
					return { block: true, reason: "[ask-anti-bundling] Tối đa 3 câu hỏi Vùng Đỏ trong 1 lần gọi ask." };
				}
				if (openTodoCount > 1) {
					askWarned = true;
					return { block: true, reason: "[non-blocking-queue] CẤM gọi ask chặn luồng khi còn nhánh độc lập chưa chạy xong (AI_RULES.md §3)." };
				}
			}
			const handleWrite = event.toolName === "write" && typeof input.path === "string" && input.path.startsWith("agent://");
			if (event.toolName === "task" || handleWrite) {
				const root = findRepoRoot(ctx.cwd);
				if (root) {
					const sessFile = ctx.sessionManager?.getSessionFile?.();
					const dc = callRustHook<{ block?: boolean; reason?: string }>(root, "omp-dispatch", {
						cwd: ctx.cwd,
						toolName: event.toolName,
						input,
						sessionId: ctx.sessionManager?.getSessionId?.() || "omp-main",
						// `local://` của main nằm ở `<session>/local` cạnh tệp `<session>.jsonl`.
						...(typeof sessFile === "string" && sessFile ? { localRoot: join(sessFile.replace(/\.jsonl$/, ""), "local") } : {}),
					});
					if (dc?.block && dc.reason) return { block: true, reason: dc.reason };
				}
			}
		} catch { /* fail-open */ }
		return undefined;
	});

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	pi.on("tool_result", (event: any, ctx: any) => {
		if (ctx.agent?.name === "advisor") return;
		if (event.toolName === "todo" && event.details?.phases) {
			openTodoCount = 0;
			for (const ph of event.details.phases) {
				for (const t of ph?.tasks ?? []) if (t?.status !== "completed" && t?.status !== "cancelled") openTodoCount += 1;
			}
		}
		const isMain = ctx.agent?.kind === "main";
		const pressureCounted = isMain && MAIN_GATED_TOOLS[event.toolName] === true;
		if (!pressureCounted && !shouldRunToolResultHook(event.toolName, event.input)) return;
		const root = findRepoRoot(ctx.cwd);
		if (!root) return;
		const res = callRustHook<{ notices?: string[] }>(root, "omp-lifecycle", {
			op: "tool_result",
			cwd: ctx.cwd,
			sessionId: ctx.sessionManager?.getSessionId?.() || "omp-main",
			toolName: event.toolName,
			input: event.input ?? {},
			agentName: ctx.agent?.name ?? "",
			isSub: !isMain,
			isError: typeof event.isError === "boolean" ? event.isError : null,
			...(typeof event.details?.exitCode === "number" ? { exitCode: event.details.exitCode } : {}),
			// Chỉ `task` cần nội dung: Rust tìm dòng BLOCKER/needs_build trong kết quả subagent.
			...(event.toolName === "task" ? { outputText: taskOutputText(event.content) } : {}),
		});
		const notices = Array.isArray(res?.notices) ? res.notices.filter(Boolean) : [];
		// Cảnh báo mềm (warn_only) từ boundary-guard được chuyển qua đây vì hook tool_call không có kênh additionalContext.
		const pending = (globalThis as { __cogainGuardNotices?: string[] }).__cogainGuardNotices;
		if (Array.isArray(pending) && pending.length > 0) notices.push(...pending.splice(0));
		return notices.length > 0 ? { additionalContext: notices.join("\n\n") } : undefined;
	});

	// Thuật ngữ nội bộ trong câu trả lời Main: Rust đo, ghi báo cáo và xếp nhắc vào notice lượt sau.
	pi.on("agent_end", (event: unknown, ctx: unknown) => {
		if (readField(readField(ctx, "agent"), "kind") === "sub") return;
		const cwd = readField(ctx, "cwd");
		if (typeof cwd !== "string") return;
		const root = findRepoRoot(cwd);
		if (!root) return;
		const text = lastAssistantText(readField(event, "messages"));
		if (!text) return;
		callRustHook(root, "omp-lifecycle", { op: "assistant_text", cwd, sessionId: sessionIdOf(ctx), text, isSub: false });
	});

	function readField(obj: unknown, key: string): unknown {
		return obj && typeof obj === "object" && key in obj ? obj[key] : undefined;
	}

	function textOf(content: unknown): string {
		if (typeof content === "string") return content;
		if (!Array.isArray(content)) return "";
		const parts: unknown[] = content;
		return parts
			.flatMap((p) => {
				const t = readField(p, "text");
				return readField(p, "type") === "text" && typeof t === "string" ? [t] : [];
			})
			.join("\n");
	}

	function lastAssistantText(messages: unknown): string {
		if (!Array.isArray(messages)) return "";
		const list: unknown[] = messages;
		for (let i = list.length - 1; i >= 0; i--) {
			if (readField(list[i], "role") !== "assistant") continue;
			const text = textOf(readField(list[i], "content"));
			if (text.trim()) return text;
		}
		return "";
	}

	function sessionIdOf(ctx: unknown): string {
		const getId = readField(readField(ctx, "sessionManager"), "getSessionId");
		if (typeof getId !== "function") return "omp-main";
		const id: unknown = getId.call(readField(ctx, "sessionManager"));
		return typeof id === "string" && id ? id : "omp-main";
	}

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	pi.on("session.compacting", (_event: any, ctx: any) => {
		if (ctx.agent?.kind === "main") {
			return { context: ["[Sau Nén Ngữ Cảnh] BẮT BUỘC trả lời Tiếng Việt có dấu đầy đủ (AI_RULES.md §7); dùng cogain-lsp symbols/xform/verify (hoặc check/test-be) thay vòng lặp thủ công, đọc mã bằng tool read và không gom rg/find vào eval."] };
		}
		return undefined;
	});

	// eslint-disable-next-line @typescript-eslint/no-explicit-any
	pi.on("session_stop", (event: any, ctx: any) => {
		try {
			if (ctx.agent?.name === "advisor" || event.signal?.aborted || event.stop_hook_active) return;
			const root = findRepoRoot(ctx.cwd);
			if (!root) return;
			const op = ctx.agent?.kind === "sub" ? "subagent_stop_gate" : "stop_gate";
			const gate = callRustHook<{ decision?: string; reason?: string }>(root, "omp-lifecycle", {
				op,
				cwd: ctx.cwd,
				sessionId: ctx.sessionManager?.getSessionId?.() || "omp-main",
				agentName: ctx.agent?.name ?? "",
				lastAssistantText: extractText(event.last_assistant_message),
				stopHookActive: Boolean(event.stop_hook_active),
			});
			if (gate?.decision === "block" && gate.reason) return { decision: "block", reason: gate.reason };
		} catch { /* fail-open */ }
		return undefined;
	});
}
