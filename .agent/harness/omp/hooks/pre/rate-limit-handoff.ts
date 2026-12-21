/**
 * Mỗi phiên chỉ dùng 1 tài khoản/model (user chốt 20/12/2026): đổi giữa phiên làm mất cache toàn bộ context, nên bắt buộc bàn giao sang phiên mới.
 */
const RATE_LIMIT_RE = /\b429\b|\b529\b|rate.?limit|usage limit|too many requests|quota|overloaded|limit reached/i;
const HANDOFF_STEPS =
	"Dừng việc ngay, không giao thêm agent. Ghi bàn giao vào `.planning/handoff/<session-id>.md` gồm: mục tiêu, việc đã xong, việc đang dở, bước tiếp theo, tệp và agent liên quan. Sau đó báo user mở phiên mới và đính kèm tệp bàn giao.";

interface RetryErrorUpdate {
	note?: string;
	retryRecovery?: { recovery?: string } | string;
}
interface RetryEndEvent {
	success?: boolean;
	finalError?: string;
	retryErrors?: RetryErrorUpdate[];
}
export type HandoffAction = { kind: "switched" | "exhausted"; detail: string } | null;

const recoveryOf = (u: RetryErrorUpdate) => (typeof u.retryRecovery === "string" ? u.retryRecovery : u.retryRecovery?.recovery);

export function classifyRetryEnd(event: RetryEndEvent): HandoffAction {
	if (event.success) {
		const switched = (event.retryErrors ?? []).find(u => recoveryOf(u) === "credential" || recoveryOf(u) === "model");
		return switched ? { kind: "switched", detail: switched.note ?? recoveryOf(switched) ?? "" } : null;
	}
	const err = event.finalError ?? "";
	return err !== "Retry cancelled" && RATE_LIMIT_RE.test(err) ? { kind: "exhausted", detail: err } : null;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any -- API extension omp không có kiểu công khai, giống các hook cùng thư mục.
export default function rateLimitHandoff(pi: any): void {
	if (process.env.COGAIN_PANEL_MODE === "1") return;
	// eslint-disable-next-line @typescript-eslint/no-explicit-any -- như trên.
	pi.on("auto_retry_end", (event: RetryEndEvent, ctx: any) => {
		if (ctx.agent?.kind !== "main") return;
		const action = classifyRetryEnd(event);
		if (!action) return;
		if (action.kind === "switched") {
			const content = `[Bắt buộc] omp vừa đổi tài khoản/model sau rate limit (${action.detail}). Mỗi phiên chỉ dùng 1 tài khoản. ${HANDOFF_STEPS}`;
			pi.sendMessage({ customType: "cogain-rate-limit-handoff", content, display: true }, { deliverAs: "aside" });
			return;
		}
		// Model đang bị chặn nên không thể tự bàn giao; `/handoff --local` không cần gọi model.
		ctx.ui?.notify?.(`Rate limit, đã hết lượt thử lại (${action.detail}). Chạy \`/handoff --local\` rồi \`/new\` và đính kèm tệp bàn giao.`, "warning");
	});
}
