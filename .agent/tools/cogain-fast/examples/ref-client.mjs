// Client đối chứng (Node, không dependency): đo tuần tự một URL.
// In p50/p95/p99 độ trễ client (nearest-rank, giống bench.mjs) và, nếu máy chủ gửi X-Server-Ms,
// thêm p50 của thời gian máy chủ và của phần chênh (client - máy chủ) theo từng request.
// Dùng: node examples/ref-client.mjs <url> [runs=50] [warmup=0] --accept-encoding <giá trị>
// `--accept-encoding` là BẮT BUỘC (ví dụ `identity` hoặc `gzip, deflate`); không có thì thoát 4.
// Header từ biến môi trường COGAIN_MEASURE_HEADERS (JSON map) được gộp vào; cờ ghi đè header cùng tên.
// Kết quả có `raw`: từng mẫu đo gồm status, ms (client), serverMs, bytes và content-encoding.
const args = process.argv.slice(2);
const aeIdx = args.indexOf("--accept-encoding");
const acceptEncoding = aeIdx >= 0 ? args[aeIdx + 1] : undefined;
const [url, runsArg = "50", warmupArg = "0"] = args.filter((_, i) => i !== aeIdx && i !== aeIdx + 1);
if (!url || acceptEncoding === undefined) {
  console.error("Cách dùng: node examples/ref-client.mjs <url> [runs] [warmup] --accept-encoding <giá trị>");
  process.exit(4);
}
const runs = Number(runsArg);
const warmup = Number(warmupArg);

// Gộp header: khóa đưa về chữ thường để cờ ghi đè đúng header cùng tên.
const headers = {};
const fromEnv = process.env.COGAIN_MEASURE_HEADERS ? JSON.parse(process.env.COGAIN_MEASURE_HEADERS) : {};
for (const [k, v] of Object.entries(fromEnv)) headers[k.toLowerCase()] = v;
headers["accept"] ??= "*/*";
headers["accept-encoding"] = acceptEncoding;

async function timed(u) {
  const t0 = performance.now();
  const res = await fetch(u, { headers });
  const body = await res.arrayBuffer();
  const elapsed = performance.now() - t0;
  const server = Number(res.headers.get("x-server-ms"));
  return {
    status: res.status,
    elapsed,
    serverMs: Number.isFinite(server) && res.headers.has("x-server-ms") ? server : null,
    bytes: body.byteLength,
    contentEncoding: res.headers.get("content-encoding"),
  };
}

// Nearest-rank: x[ceil(q*n)-1], giống bench.mjs.
function percentile(sorted, q) {
  const len = sorted.length;
  return sorted[Math.min(len - 1, Math.ceil(q * len) - 1)];
}

for (let i = 0; i < warmup; i++) await timed(url);
const el = [];
const sv = [];
const ov = [];
const raw = [];
for (let i = 0; i < runs; i++) {
  const s = await timed(url);
  el.push(s.elapsed);
  if (s.serverMs !== null) {
    sv.push(s.serverMs);
    ov.push(s.elapsed - s.serverMs);
  }
  raw.push({
    status: s.status,
    ms: +s.elapsed.toFixed(3),
    serverMs: s.serverMs,
    bytes: s.bytes,
    contentEncoding: s.contentEncoding,
  });
}
const sortNum = (a) => a.slice().sort((x, y) => x - y);
const e = sortNum(el);
const out = {
  n: e.length,
  acceptEncoding,
  p50_ms: +percentile(e, 0.5).toFixed(3),
  p95_ms: +percentile(e, 0.95).toFixed(3),
  p99_ms: +percentile(e, 0.99).toFixed(3),
  raw,
};
if (sv.length > 0) {
  const s = sortNum(sv);
  const o = sortNum(ov);
  out.serverP50_ms = +percentile(s, 0.5).toFixed(3);
  out.overheadP50_ms = +percentile(o, 0.5).toFixed(3);
  out.overheadP95_ms = +percentile(o, 0.95).toFixed(3);
}
console.log(JSON.stringify(out));
