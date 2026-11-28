import { createHash } from 'node:crypto';
import { existsSync, lstatSync, readFileSync, readdirSync, realpathSync } from 'node:fs';
import { basename, dirname, isAbsolute, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { computeSourceSnapshot } from './task-contract.mjs';

const schema = JSON.parse(readFileSync(new URL('../contracts/ui-evidence.schema.json', import.meta.url), 'utf8'));
const EVIDENCE_ROOT = '.agent/reports/ui-evidence';
export const canonicalJson = (value) => JSON.stringify(value, (_, item) => item && typeof item === 'object' && !Array.isArray(item) ? Object.fromEntries(Object.keys(item).sort().map((key) => [key, item[key]])) : item);
export const digestUiEvidence = (value) => createHash('sha256').update(typeof value === 'string' || Buffer.isBuffer(value) ? value : canonicalJson(value)).digest('hex');
const result = (status, errors = []) => ({ status, errors });
const equal = (left, right) => canonicalJson(left) === canonicalJson(right);
const hasPathPrefix = (root, path) => path === root || path.startsWith(`${root}${sep}`);
const appNames = '(?:bizdoc|crm|erp|helpdesk|hrm|interactive|workflow)';
const allowedSource = new RegExp(`^(?:frontend/${appNames}/(?:src(?:/.*)?|public(?:/.*)?|package\\.json|vite\\.config\\.[cm]?[jt]s|index\\.html)|frontend/shared(?:/.*)?|(?:package\\.json|package-lock\\.json|pnpm-lock\\.yaml|yarn\\.lock|bun\\.lockb?))$`);
const publicSource = /\.(?:[cm]?[jt]sx?|css|scss|json|html|ya?ml|lock|lockb|svg|png|jpe?g|webp|gif|ico|woff2?|ttf|otf|eot)$/i;
const privateSource = /(?:^|\/)(?:\.env(?:\..*)?|secrets?|credentials?|playwright-report|test-results|dist|build|coverage|node_modules|\.tanstack|\.vite|\.next|\.auth|\.playwright|\.storage)(?:\/|$)|(?:^|\/)(?:storageState[^/]*\.json|storage-state[^/]*\.json)$/i;
const rootMetadata = ['package.json', 'package-lock.json', 'pnpm-lock.yaml', 'yarn.lock', 'bun.lock', 'bun.lockb'];

function scopeCovers(sourcePaths, target) {
  return sourcePaths.some((scope) => {
    const base = scope.replace(/\/\*\*?$/, '');
    return target === scope || target === base || target.startsWith(`${base}/`);
  });
}

function validateSourcePaths(sourcePaths) {
  if (!Array.isArray(sourcePaths) || !sourcePaths.length) throw new Error('source_paths must be a non-empty array');
  for (const item of sourcePaths) {
    if (typeof item !== 'string' || item.includes('\\') || item.includes('*') || item.includes('?') || item.split('/').some((part) => !part || part === '.' || part === '..') || !allowedSource.test(item) || privateSource.test(item)) {
      throw new Error(`Non-canonical UI source scope: ${String(item)}`);
    }
  }
  if (new Set(sourcePaths).size !== sourcePaths.length) throw new Error('UI source scope contains duplicate paths');
  return [...sourcePaths].sort();
}

function collectPublicSource(files, absolute, relativePath) {
  if (privateSource.test(relativePath)) return;
  const stat = lstatSync(absolute);
  if (stat.isSymbolicLink()) throw new Error(`Symbolic links are not allowed in UI source scope: ${relativePath}`);
  if (stat.isDirectory()) {
    for (const name of readdirSync(absolute).sort()) collectPublicSource(files, resolve(absolute, name), `${relativePath}/${name}`);
  } else if (stat.isFile() && publicSource.test(basename(relativePath))) files.push(relativePath);
}

export function computeUiSourceIdentity(repoRoot, sourcePaths) {
  const root = realpathSync(repoRoot);
  sourcePaths = validateSourcePaths(sourcePaths);
  const files = [];
  for (const item of sourcePaths) {
    if (typeof item !== 'string' || isAbsolute(item) || item.includes('\\') || item.split('/').includes('..') || !allowedSource.test(item) || privateSource.test(item)) {
      throw new Error(`Unsafe UI source scope: ${String(item)}`);
    }
    const absolute = resolve(root, item);
    if (!hasPathPrefix(root, absolute)) throw new Error('UI source scope escapes repository');
    if (existsSync(absolute)) {
      if (lstatSync(absolute).isSymbolicLink()) throw new Error(`Symbolic links are not allowed in UI source scope: ${item}`);
      if (!hasPathPrefix(root, realpathSync(absolute))) throw new Error('UI source scope resolves outside repository');
      collectPublicSource(files, absolute, item);
    }
  }
  const sourceFiles = [...new Set(files)].sort();
  if (!sourceFiles.length) throw new Error('UI source scope contains no public source files');
  return computeSourceSnapshot(root, sourcePaths, { sourceFiles }).identity;
}

function validObject(value, title) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`${title} must be an object`);
  const variant = schema.oneOf.find((item) => item.properties.kind.const === value.kind);
  if (!variant) throw new Error(`${title}.kind is unsupported`);
  const validate = (item, definition, label) => {
    if (definition.$ref) return validate(item, schema.$defs[definition.$ref.split('/').at(-1)], label);
    for (const clause of definition.allOf || []) validate(item, clause, label);
    if (definition.if) {
      let matches = true;
      try { validate(item, definition.if, label); } catch { matches = false; }
      if (matches && definition.then) validate(item, definition.then, label);
      else if (!matches && definition.else) validate(item, definition.else, label);
    }
    if (definition.const !== undefined && item !== definition.const) throw new Error(`${label} is invalid`);
    if (definition.enum && !definition.enum.includes(item)) throw new Error(`${label} is invalid`);
    const type = definition.type || (definition.properties ? 'object' : undefined);
    const actual = item === null ? 'null' : Array.isArray(item) ? 'array' : Number.isInteger(item) ? 'integer' : typeof item;
    if (type && ![type].flat().includes(actual) && !(type === 'number' && actual === 'integer')) throw new Error(`${label} has invalid type`);
    if (actual === 'object' && item !== null && !Array.isArray(item)) {
      for (const key of definition.required || []) if (!Object.hasOwn(item, key)) throw new Error(`${label}.${key} is required`);
      for (const [key, entry] of Object.entries(item)) {
        const child = definition.properties?.[key];
        if (child) validate(entry, child, `${label}.${key}`);
        else if (definition.additionalProperties === false) throw new Error(`${label}.${key} is unknown`);
        else if (definition.additionalProperties && typeof definition.additionalProperties === 'object') validate(entry, definition.additionalProperties, `${label}.${key}`);
      }
      return;
    }
    if (Array.isArray(item)) {
      if (item.length < (definition.minItems || 0) || (definition.maxItems !== undefined && item.length > definition.maxItems)) throw new Error(`${label} has invalid item count`);
      if (definition.uniqueItems && new Set(item.map(canonicalJson)).size !== item.length) throw new Error(`${label} has duplicate entries`);
      if (definition.items) item.forEach((entry, index) => validate(entry, definition.items, `${label}[${index}]`));
    }
    if (typeof item === 'string') {
      if ((definition.minLength && item.trim().length < definition.minLength) || (definition.pattern && !new RegExp(definition.pattern).test(item))) throw new Error(`${label} is invalid`);
      if (definition.format === 'uri' && !URL.canParse(item)) throw new Error(`${label} must be a URI`);
      if (definition.format === 'date-time' && !Number.isFinite(Date.parse(item))) throw new Error(`${label} must be a date-time`);
    }
    if (typeof item === 'number') {
      if (definition.minimum !== undefined && item < definition.minimum) throw new Error(`${label} is below minimum`);
      if (definition.maximum !== undefined && item > definition.maximum) throw new Error(`${label} is above maximum`);
    }
  };
  validate(value, variant, title);
  return variant.title;
}

function safeDocumentPath(root, value, label) {
  if (typeof value !== 'string' || isAbsolute(value) || value.includes('\\') || value.split('/').includes('..')) throw new Error(`${label} artifact path is unsafe`);
  const absolute = resolve(root, value);
  const evidenceRoot = resolve(root, EVIDENCE_ROOT);
  if (!hasPathPrefix(evidenceRoot, absolute)) throw new Error(`${label} artifact path must be under ${EVIDENCE_ROOT}`);
  rejectSymlinkComponents(root, absolute, label);
  const real = realpathSync(absolute);
  const realEvidenceRoot = realpathSync(evidenceRoot);
  if (!hasPathPrefix(root, realEvidenceRoot) || !hasPathPrefix(realEvidenceRoot, real) || !lstatSync(absolute).isFile()) throw new Error(`${label} resolves outside evidence artifacts`);
  return real;
}

function readDocument(root, value, label) {
  return JSON.parse(readFileSync(safeDocumentPath(root, value, label), 'utf8'));
}

function rejectSymlinkComponents(root, target, label) {
  const pathFromRoot = relative(root, target);
  if (pathFromRoot === '..' || pathFromRoot.startsWith(`..${sep}`) || isAbsolute(pathFromRoot)) throw new Error(`${label} artifact path escapes repository`);
  let current = root;
  for (const component of pathFromRoot.split(sep).filter(Boolean)) {
    current = resolve(current, component);
    let stat;
    try { stat = lstatSync(current); }
    catch (error) {
      if (error.code === 'ENOENT') break;
      throw error;
    }
    if (stat.isSymbolicLink()) throw new Error(`${label} artifact path contains a symbolic link`);
  }
}

function imageMetadata(buffer) {
  const signature = [137, 80, 78, 71, 13, 10, 26, 10];
  if (buffer.length < 24 || signature.some((byte, index) => buffer[index] !== byte) ||
      String.fromCharCode(...buffer.subarray(12, 16)) !== 'IHDR') {
    throw new Error('Image is not a valid PNG');
  }
  const view = new DataView(buffer.buffer, buffer.byteOffset, buffer.byteLength);
  const width = view.getUint32(16);
  const height = view.getUint32(20);
  if (!width || !height || width > 10000 || height > 10000) throw new Error('PNG dimensions are invalid');
  return { width, height };
}

function safeArtifactFile(artifactRoot, value, label) {
  if (typeof value !== 'string' || isAbsolute(value) || value.includes('\\') || value.split('/').includes('..')) throw new Error(`${label} artifact path is unsafe`);
  const absolute = resolve(artifactRoot, value);
  if (!hasPathPrefix(artifactRoot, absolute)) throw new Error(`${label} artifact path escapes evidence directory`);
  rejectSymlinkComponents(artifactRoot, absolute, label);
  const real = realpathSync(absolute);
  if (!hasPathPrefix(realpathSync(artifactRoot), real) || !lstatSync(absolute).isFile()) throw new Error(`${label} resolves outside evidence directory`);
  return real;
}

function checkPlan(plan, repoRoot = null) {
  if (validObject(plan, 'plan') !== 'Plan') throw new Error('Plan document kind is invalid');
  const sourcePaths = validateSourcePaths(plan.source_paths);
  if (plan.routes.length === 0 || plan.viewports.length === 0) throw new Error('Capture matrix must not be empty');
  if (plan.viewports.some(({ width, height }) => !Number.isInteger(width) || width < 320 || !Number.isInteger(height) || height < 240)) throw new Error('Plan contains invalid viewport dimensions');
  if (new Set(plan.routes.map((item) => `${item.path}\u0000${item.state}`)).size !== plan.routes.length) throw new Error('Plan contains duplicate route/state entries');
  if (new Set(plan.viewports.map((item) => `${item.width}x${item.height}`)).size !== plan.viewports.length) throw new Error('Plan contains duplicate viewports');
  const base = new URL(plan.base_url);
  if (base.protocol !== 'http:' || !['127.0.0.1', 'localhost', '[::1]'].includes(base.hostname) || base.username || base.password) throw new Error('Plan base_url must be an explicit HTTP loopback URL');
  const appSrc = `frontend/${plan.app}/src`;
  if (!sourcePaths.includes(appSrc) || !sourcePaths.includes('frontend/shared')) {
    throw new Error('Source scope must include the complete selected app src and frontend/shared directories');
  }
  const app = `frontend/${plan.app}`;
  const appPublic = `${app}/public`;
  const publicMetadata = [
    ...rootMetadata,
    `${app}/package.json`,
    `${app}/index.html`,
    ...['js', 'cjs', 'mjs', 'ts', 'cts', 'mts'].map((extension) => `${app}/vite.config.${extension}`),
  ];
  if (repoRoot) {
    if (existsSync(resolve(repoRoot, appPublic)) && !scopeCovers(sourcePaths, appPublic)) throw new Error(`Source scope omits existing public source directory: ${appPublic}`);
    for (const file of publicMetadata) {
      if (existsSync(resolve(repoRoot, file)) && !scopeCovers(sourcePaths, file)) throw new Error(`Source scope omits existing public metadata: ${file}`);
    }
  }
  if (['seeded', 'mixed'].includes(plan.data.mode) && (!['development', 'test'].includes(plan.data.environment) || !plan.data.run_id || !plan.data.provenance)) throw new Error('Seed provenance must identify a development/test environment and run ID');
  if (['mock', 'mixed'].includes(plan.data.mode) && (!Array.isArray(plan.fixtures) || !plan.fixtures.length)) throw new Error('Mock or mixed data requires route fixtures');
  if (plan.baseline && (typeof plan.baseline.path !== 'string' || isAbsolute(plan.baseline.path) || plan.baseline.path.includes('\\') || plan.baseline.path.split('/').includes('..'))) throw new Error('Plan baseline path is unsafe');
  for (const fixture of plan.fixtures || []) {
    const url = new URL(fixture.path, 'http://fixture.invalid');
    if (url.origin !== 'http://fixture.invalid' || !url.pathname.startsWith('/api/') || /auth|login|token|session/i.test(url.pathname)) throw new Error('Fixture route is not an allowed API path');
  }
  for (const route of plan.routes) {
    const target = new URL(route.path, base);
    if (target.origin !== base.origin || target.username || target.password) throw new Error(`Route escapes the planned loopback origin: ${route.path}`);
  }
  return plan;
}

function semanticValidation({ plan, evidence, review, imageDigests, currentIdentity, repoRoot }) {
  checkPlan(plan, repoRoot);
  if (!currentIdentity || !equal(validateSourcePaths(plan.source_paths), validateSourcePaths(currentIdentity.source_paths))) throw new Error('Current source identity does not match the planned source scope');
  if (validObject(evidence, 'evidence') !== 'Capture' || validObject(review, 'review') !== 'Review') throw new Error('Input document kinds do not match their roles');
  const planDigest = digestUiEvidence(plan);
  const evidenceDigest = digestUiEvidence(evidence);
  if (evidence.plan_digest !== planDigest || review.plan_digest !== planDigest || review.evidence_digest !== evidenceDigest) throw new Error('Plan/evidence/review digest linkage failed');
  if (!currentIdentity || !equal(evidence.source_before, evidence.source_after) || !equal(currentIdentity, evidence.source_after)) throw new Error('Local source identity changed since capture');
  const base = new URL(evidence.base_url);
  if (base.protocol !== 'http:' || !['127.0.0.1', 'localhost', '[::1]'].includes(base.hostname) || base.username || base.password) throw new Error('Evidence URL must be an explicit loopback development URL');
  if (base.origin !== new URL(plan.base_url).origin || evidence.data_mode !== plan.data.mode) throw new Error('Evidence origin or data mode does not match the plan');
  if (['mock', 'mixed'].includes(plan.data.mode) && evidence.fixture_fulfillments < 1) throw new Error('Mock or mixed evidence contains no fulfilled fixture request');
  if (!['mock', 'mixed'].includes(plan.data.mode) && evidence.fixture_fulfillments !== 0) throw new Error('Fixture responses are not allowed for this data mode');
  if (plan.baseline && imageDigests?.[plan.baseline.path] !== plan.baseline.sha256) throw new Error('Plan baseline digest is missing or changed');
  const evidenceTime = Date.parse(evidence.captured_at);
  if (!Number.isFinite(evidenceTime) || evidenceTime > Date.now() + 60000) throw new Error('Capture timestamp is invalid or in the future');
  const expected = new Set(plan.routes.flatMap((route) => plan.viewports.map((viewport) => `${route.path}\u0000${route.state}\u0000${viewport.width}x${viewport.height}`)));
  const seen = new Set();
  let hasUnmetPreconditions = evidence.unmet_preconditions.length > 0;
  let hasConfirmedErrors = false;
  for (const capture of evidence.captures) {
    const key = `${capture.route}\u0000${capture.state}\u0000${capture.viewport.width}x${capture.viewport.height}`;
    if (!expected.has(key) || seen.has(key)) throw new Error(`Unexpected or duplicate capture: ${capture.route}`);
    seen.add(key);
    hasUnmetPreconditions ||= capture.unmet_preconditions.length > 0;
    hasConfirmedErrors ||= capture.confirmed_errors.length > 0;
    const actual = new URL(capture.actual_url);
    if (actual.origin !== base.origin || /authentik|login|sign-in/i.test(`${actual.hostname}${actual.pathname}`)) throw new Error('Capture URL is outside the evidence origin or points to authentication');
    const planned = new URL(capture.route, base);
    if (actual.pathname !== planned.pathname || actual.search !== planned.search) throw new Error('Capture URL does not match its planned route and query');
    const itemTime = Date.parse(capture.captured_at);
    if (!Number.isFinite(itemTime) || itemTime < evidenceTime || itemTime > Date.now() + 60000) throw new Error('Capture timestamp is invalid or stale');
    for (const signal of capture.review_signals) if (!['confirmed', 'dismissed', 'needs_follow_up'].includes(signal.assessment)) throw new Error('Review signal lacks an explicit assessment');
    const digestValue = imageDigests?.[capture.image];
    if (digestValue !== capture.image_digest) throw new Error(`Image digest mismatch: ${capture.image}`);
    const metadata = imageDigests?.[`${capture.image}:metadata`];
    if (!metadata || metadata.width !== capture.image_width || metadata.height !== capture.image_height) throw new Error(`Image PNG metadata mismatch: ${capture.image}`);
    if (metadata.width !== capture.viewport.width || metadata.height !== capture.viewport.height) throw new Error(`Image dimensions do not match the planned viewport: ${capture.image}`);
    if (plan.baseline ? !equal(capture.baseline, plan.baseline) : Boolean(capture.baseline)) throw new Error('Capture baseline does not match the immutable plan baseline');
    if (capture.baseline && imageDigests?.[capture.baseline.path] !== capture.baseline.sha256) throw new Error('Baseline digest changed');
  }
  if (hasUnmetPreconditions) return result('BLOCKED', ['Evidence has unmet preconditions']);
  if (evidence.runtime_errors.serverErrors.length ||
      Object.values(evidence.runtime_errors.consoleCounts).some((count) => count > 0) || hasConfirmedErrors) {
    return result('FAIL', ['Evidence contains confirmed or runtime errors']);
  }
  if (seen.size !== expected.size) return result('BLOCKED', ['Capture matrix is incomplete']);
  if (review.reviewer === plan.implementer) throw new Error('Independent reviewer must differ from the implementer');
  const expectedImages = evidence.captures.map((capture) => capture.image_digest).sort();
  if (review.reviewed_images.length !== expectedImages.length || !equal([...review.reviewed_images].sort(), expectedImages)) throw new Error('Independent image review is incomplete');
  const expectedSignals = new Set(evidence.captures.flatMap((capture) => capture.review_signals.map((signal) => signal.code)));
  const assessedSignals = review.signal_assessments || [];
  const assessedCodes = assessedSignals.map((signal) => signal.code);
  if (new Set(assessedCodes).size !== assessedCodes.length || assessedCodes.length !== expectedSignals.size || assessedCodes.some((code) => !expectedSignals.has(code))) {
    throw new Error('Independent review did not assess every signal');
  }
  if (assessedSignals.some((signal) => signal.assessment === 'needs_follow_up')) return result('BLOCKED', ['Independent review left a signal unresolved']);
  if (assessedSignals.some((signal) => signal.assessment === 'confirmed' && signal.category !== 'taste')) return result('FAIL', ['Independent review confirmed a broken or system-drift signal']);
  if (review.findings.some((finding) => finding.category !== 'taste' && ['critical', 'major'].includes(finding.severity))) return result('FAIL', ['Independent review reported a critical or major finding']);
  if (review.findings.some((finding) => finding.category === 'broken' || finding.category === 'system_drift')) return result('FAIL', ['Independent review confirmed a broken or system-drift finding']);
  if (review.decision !== 'PASS') return result('FAIL', ['Independent review did not approve the evidence']);
  return result('PASS');
}

export function validateUiEvidencePlan(plan, repoRoot = null) {
  try {
    checkPlan(plan, repoRoot);
    return result('PASS');
  } catch (error) {
    return result('FAIL', [error.message]);
  }
}

export function validateUiEvidence(input) {
  if (!input?.currentIdentity) return result('BLOCKED', ['Current source identity is unavailable']);
  if (!input?.imageDigests || typeof input.imageDigests !== 'object') return result('NOT_RUN', ['Image digests and PNG metadata are required']);
  try {
    return semanticValidation(input);
  } catch (error) {
    return /identity|source scope|repository|outside|loopback/i.test(error.message)
      ? result('BLOCKED', [error.message])
      : result('FAIL', [error.message]);
  }
}

export function validateUiEvidenceFiles(repoRoot, planPath, evidencePath, reviewPath) {
  try {
    const root = realpathSync(repoRoot);
    const plan = readDocument(root, planPath, 'plan');
    const evidence = readDocument(root, evidencePath, 'evidence');
    const review = readDocument(root, reviewPath, 'review');
    const artifactRoot = dirname(safeDocumentPath(root, evidencePath, 'evidence'));
    const imageDigests = Object.create(null);
    for (const capture of evidence.captures || []) {
      const imagePath = safeArtifactFile(artifactRoot, capture.image, 'image');
      const buffer = readFileSync(imagePath);
      imageDigests[capture.image] = digestUiEvidence(buffer);
      imageDigests[`${capture.image}:metadata`] = imageMetadata(buffer);
      if (capture.baseline) {
        const baselinePath = safeArtifactFile(artifactRoot, capture.baseline.path, 'baseline');
        imageDigests[capture.baseline.path] = digestUiEvidence(readFileSync(baselinePath));
      }
    }
    if (plan.baseline) {
      const baselinePath = safeArtifactFile(artifactRoot, plan.baseline.path, 'baseline');
      imageDigests[plan.baseline.path] = digestUiEvidence(readFileSync(baselinePath));
      if (imageDigests[plan.baseline.path] !== plan.baseline.sha256) return result('BLOCKED', ['Baseline changed since the plan was created']);
    }
    const currentIdentity = computeUiSourceIdentity(root, plan.source_paths);
    return semanticValidation({ plan, evidence, review, imageDigests, currentIdentity, repoRoot: root });
  } catch (error) {
    if (error.code === 'ENOENT') return result('NOT_RUN', [error.message]);
    if (/identity|source scope|repository|outside|artifact|loopback/i.test(error.message)) return result('BLOCKED', [error.message]);
    return result('FAIL', [error.message]);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [, , root, plan, evidence, review] = process.argv;
  const outcome = root && plan && evidence && review
    ? validateUiEvidenceFiles(root, plan, evidence, review)
    : result('NOT_RUN', ['Usage: validate-ui-evidence.mjs <repo-root> <plan> <evidence> <review>']);
  console.log(JSON.stringify(outcome));
  if (outcome.status !== 'PASS') process.exitCode = 1;
}
