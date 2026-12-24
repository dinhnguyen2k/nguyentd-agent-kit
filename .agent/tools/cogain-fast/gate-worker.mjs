// Worker gate cho cogain-fast: node gate-worker.mjs <checkout-chính> [ref=origin/develop].
// Chạy theo lô (đường lạnh): đọc NDJSON từ stdin, mỗi dòng {id, root?, file, base?}, ghi một dòng/request ra stdout.
// Ra: {id, violations:[{file,line,warn,rule,reason}]} | {id, stale:true} | {id, error}. Dòng đầu là {ready, gateTree}.
// Nguồn gate đọc từ git tại <ref>, không từ checkout: rule luôn là bản CI sẽ chạy, kể cả khi worktree thiếu scripts/gate.
import { execFile, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import { registerHooks } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const home = process.argv[2];
const ref = process.argv[3] ?? 'origin/develop';
const Q = ['-c', 'core.quotepath=false'];
const BUF = { maxBuffer: 1 << 28 };

function gitSync(args, input) {
  const r = spawnSync('git', ['-C', home, ...Q, ...args], { input, ...BUF });
  if (r.status !== 0) throw new Error(`git ${args[0]}: ${r.stderr}`);
  return r.stdout;
}
const git = (root, args) =>
  new Promise((resolve, reject) =>
    execFile('git', ['-C', root, ...Q, ...args], BUF, (e, out) => (e ? reject(e) : resolve(out))));

const gateTree = gitSync(['rev-parse', `${ref}:scripts/gate`]).toString().trim();

// Nạp mọi module gate .mjs trực tiếp từ object git, không đụng tới tệp trên đĩa.
function installGateFromGit() {
  const names = gitSync(['ls-tree', '--name-only', gateTree]).toString().split('\n').filter((n) => n.endsWith('.mjs'));
  const out = gitSync(['cat-file', '--batch'], names.map((n) => `${gateTree}:${n}\n`).join(''));
  const sources = new Map();
  let pos = 0;
  for (const n of names) {
    const eol = out.indexOf(10, pos);
    const size = Number(out.toString('utf8', pos, eol).split(' ')[2]);
    sources.set(pathToFileURL(path.join(home, 'scripts/gate', n)).href, out.subarray(eol + 1, eol + 1 + size));
    pos = eol + size + 2;
  }
  registerHooks({
    resolve(spec, ctx, next) {
      const url = spec.startsWith('.') && ctx.parentURL ? new URL(spec, ctx.parentURL).href : spec;
      return sources.has(url) ? { url, format: 'module', shortCircuit: true } : next(spec, ctx);
    },
    load(url, ctx, next) {
      const source = sources.get(url);
      return source ? { format: 'module', source, shortCircuit: true } : next(url, ctx);
    },
  });
}
installGateFromGit();
const load = (n) => import(pathToFileURL(path.join(home, 'scripts/gate', n)).href);
const [{ analyzeDiff }, { analyzeBackendDiff }] = await Promise.all(
  ['fe-diff-rules.mjs', 'be-conventions.mjs'].map(load));

// Diff -U0 của một tệp so với base; tệp mới chưa add thì dựng diff từ nội dung đĩa.
async function diffOf(root, file, base) {
  const patch = async (...tail) =>
    (await git(root, ['diff', '-U0', '--no-ext-diff', '--src-prefix=a/', '--dst-prefix=b/', ...tail])).toString();
  const diff = await patch(base, '--', file);
  if (diff.includes('\nnew file mode ')) {
    // Diff giới hạn theo đường dẫn không thấy đổi tên: hỏi lại trên toàn cây rồi chỉ lấy phần sửa thật.
    const rows = (await git(root, ['diff', '--name-status', '-z', '-M', '--diff-filter=R', base])).toString().split('\0');
    const at = rows.findIndex((r, i) => i % 3 === 2 && r === file);
    return at < 0 ? diff : patch('-M', base, '--', rows[at - 1], file);
  }
  if (diff || (await git(root, ['ls-files', '--', file])).length) return diff;
  // Tệp mới chưa add: mọi dòng là dòng thêm.
  const lines = fs.readFileSync(path.join(root, file), 'utf8').replace(/\r?\n$/, '').split(/\r?\n/);
  return `diff --git a/${file} b/${file}\nnew file mode 100644\n--- /dev/null\n+++ b/${file}\n@@ -0,0 +1,${lines.length} @@\n${lines.map((l) => `+${l}`).join('\n')}\n`;
}

// Ba thông báo FE chưa in mã rule (fe-diff-rules.mjs), phải suy ra từ nội dung.
function ruleOf(reason) {
  const tagged = /^\[([a-z0-9-]+)\]/.exec(reason)?.[1];
  if (tagged) return tagged;
  if (reason.includes('as unknown as')) return 'no-double-cast';
  if (reason.includes('`any`')) return 'no-explicit-any';
  if (reason.includes('-components')) return 'route-internal-import';
  return 'unknown';
}

async function check({ root = home, file, base = 'HEAD' }) {
  const [text, tree] = await Promise.all([diffOf(root, file, base), git(home, ['rev-parse', `${ref}:scripts/gate`])]);
  if (tree.toString().trim() !== gateTree) return null;
  // Gate FE lọc --diff-filter=AM nên bỏ qua tệp đổi tên; gate BE lọc ACMR nên vẫn xét phần sửa.
  if (!file.endsWith('.cs')) return text.includes('\nrename from ') ? [] : analyzeDiff(text, root).map(fe);
  return backend(file, text, (p) => fs.readFileSync(path.join(root, p), 'utf8'));
}

const fe = (v) => ({ file: v.file, line: v.line, warn: false, rule: ruleOf(v.reason), reason: v.reason });

function backend(file, diffOutput, readFile) {
  const { errors, warnings } = analyzeBackendDiff({
    entries: [{ status: diffOutput.includes('\nnew file mode ') ? 'A' : diffOutput.includes('\nrename from ') ? 'R' : 'M', path: file }],
    diffOutput,
    readFile,
  });
  return [...errors.map((v) => ({ ...v, warn: false })), ...warnings.map((w) => ({ ...w, warn: true, line: w.lineNumbers?.[0] }))]
    .map((v) => ({ file: v.file, line: v.line, warn: v.warn, rule: v.rule, reason: v.lines.join(' ') }));
}

// Không dùng readline: nó cắt cả ở U+2028/U+2029, hai ký tự JSON cho phép để nguyên trong chuỗi.
async function* lines(stream) {
  stream.setEncoding('utf8');
  let rest = '';
  for await (const chunk of stream) {
    const parts = (rest + chunk).split('\n');
    rest = parts.pop();
    yield* parts;
  }
  if (rest) yield rest;
}

const send = (o) => process.stdout.write(`${JSON.stringify(o)}\n`);
send({ ready: true, gateTree });
for await (const line of lines(process.stdin)) {
  const req = JSON.parse(line);
  try {
    const violations = await check(req);
    if (!violations) {
      send({ id: req.id, stale: true });
      process.exit(0);
    }
    send({ id: req.id, violations });
  } catch (e) {
    send({ id: req.id, error: String(e.message ?? e).slice(0, 300) });
  }
}
process.exit(0);
