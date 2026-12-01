#!/usr/bin/env node

import { createHash } from 'node:crypto';
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';
import { deflateSync } from 'node:zlib';
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';
import { evaluateBoundaryPayload } from './agent-boundary-guard.mjs';
import {
  armSessionContinuation,
  buildChangedLinesMapFromChecks,
  checkLspCircuit,
  evaluateMainStopGate,
  inferLspLanguage,
  isLspFailureOrTimeout,
  isLspToolCall,
  LSP_CIRCUIT_TTL_MS,
  recordLspOutcome,
  recordSessionSliceCompleted,
  recordSessionToolOutcome,
  resetSessionTurnCounters,
  updateSessionTodoState,
} from './agent-lifecycle-core.mjs';
import { deriveTaskManifest, readLegacyEvidence, readTaskContract, readTaskLifecycle, validateContractSchema } from './task-contract.mjs';
import { prepareDispatchAssignment } from './dispatch-contract.mjs';
import {
  auditTsxUx,
  calculateViewportBudget,
  catalogUiPrimitives,
  inspectAppPalette,
  validateUxBlueprint,
} from '../harness/ui-ux/engine.mjs';

const repoRoot = process.cwd();
const isStandaloneKit = existsSync(join(repoRoot, 'bin', 'install.js')) && existsSync(join(repoRoot, 'core', '.agent-core'));
const skillRoot = join(repoRoot, '.agent', 'skills');
const quarantineSkillRoot = join(repoRoot, '.agent', 'quarantine', 'skills');
const agentRoot = join(repoRoot, '.agent', 'agents');
const workflowRoot = join(repoRoot, '.agent', 'workflows');
const evalRoot = join(repoRoot, '.agent', 'evals', 'cases');
const governancePath = join(repoRoot, '.agent', 'knowledge', 'skill-governance.json');
const contractRoot = join(repoRoot, '.agent', 'contracts');
const registryPath = join(contractRoot, 'agent-registry.json');
const manifestSchemaPath = join(contractRoot, 'task-manifest.schema.json');
const contextBudgetPath = join(contractRoot, 'context-budget.json');
const metricsSchemaPath = join(contractRoot, 'agent-run-metrics.schema.json');
const errors = [];
const warnings = [];
const allowedSkillFrontmatterFields = new Set(['name', 'description', 'license', 'compatibility', 'metadata', 'allowed-tools']);

function walk(directory, predicate = () => true) {
  if (!existsSync(directory)) return [];
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules') return [];
      return walk(path, predicate);
    }
    return predicate(path) ? [path] : [];
  });
}

function parseFrontmatter(path) {
  const content = readFileSync(path, 'utf8');
  const match = content.match(/^---\s*\n([\s\S]*?)\n---\s*\n/);
  if (!match) return { content, metadata: null };
  const metadata = {};
  let continuationKey = null;
  let continuationKind = null;
  for (const line of match[1].split('\n')) {
    if (continuationKey && continuationKind === 'list' && /^\s*-\s+/.test(line)) {
      const item = line.replace(/^\s*-\s+/, '').trim().replace(/^['"]|['"]$/g, '');
      if (item) metadata[continuationKey] = `${metadata[continuationKey]} ${item}`.trim();
      continue;
    }
    if (continuationKey && continuationKind === 'scalar' && /^\s+\S/.test(line)) {
      metadata[continuationKey] = `${metadata[continuationKey]} ${line.trim()}`.trim();
      continue;
    }
    continuationKey = null;
    continuationKind = null;
    const field = line.match(/^([A-Za-z][A-Za-z0-9_-]*):\s*(.*)$/);
    if (!field) continue;
    const value = field[2].trim();
    metadata[field[1]] = value === '>' || value === '|' || value === '' ? '' : value.replace(/^['"]|['"]$/g, '');
    if (value === '>' || value === '|') {
      continuationKey = field[1];
      continuationKind = 'scalar';
    } else if (value === '') {
      continuationKey = field[1];
      continuationKind = 'list';
    }
  }
  return { content, metadata };
}

const quarantinedSkillNames = new Set(['webapp-testing', 'concise-planning', 'strategic-research', 'docs-architect', 'incident-responder']);
const skills = new Map();
for (const skillFile of walk(skillRoot, (path) => path.endsWith('/SKILL.md'))) {
  const directoryName = relative(skillRoot, dirname(skillFile)).split('/').at(-1);
  const { content, metadata } = parseFrontmatter(skillFile);
  const label = relative(repoRoot, skillFile);
  if (!metadata) {
    errors.push(`${label}: missing YAML frontmatter`);
    continue;
  }
  if (!metadata.name) errors.push(`${label}: missing name`);
  if (!metadata.description) errors.push(`${label}: missing description`);
  if (metadata.name && metadata.name !== directoryName) {
    errors.push(`${label}: name '${metadata.name}' does not match directory '${directoryName}'`);
  }
  for (const match of content.match(/^---\s*\n([\s\S]*?)\n---\s*\n/)?.[1].matchAll(/^([A-Za-z][A-Za-z0-9_-]*):/gm) ?? []) {
    if (!allowedSkillFrontmatterFields.has(match[1])) {
      warnings.push(`${label}: non-portable top-level frontmatter field '${match[1]}'; move it under metadata`);
    }
  }
  if (metadata.name) skills.set(metadata.name, { file: skillFile, content, metadata });
  const lines = content.split('\n').length;
  const bytes = Buffer.byteLength(content, 'utf8');
  if (lines > 200 || bytes > 12288) {
    errors.push(`${label}: ${lines} lines / ${bytes} bytes exceeds hard cap (200 lines / 12288 bytes); move detail to references/`);
  } else if (lines > 120 || bytes > 8192) {
    warnings.push(`${label}: ${lines} lines / ${bytes} bytes; consider keeping SKILL.md <= 120 lines / 8192 bytes`);
  }
  const isThinAdapter = existsSync(join(workflowRoot, `${directoryName}.md`)) && /bộ chuyển tiếp workflow|workflow adapter|làm theo [`']?\.agent\/workflows\//i.test(content);
  if (isThinAdapter && (lines > 24 || bytes > 2048)) {
    warnings.push(`${label}: thin workflow adapter is ${lines} lines / ${bytes} bytes (target <= 24 lines / 2048 bytes)`);
  }
  if (metadata.description && !/\buse\b|\bwhen\b/i.test(metadata.description)) {
    warnings.push(`${label}: description has no clear activation trigger`);
  }
}

const quarantinedSkills = new Map();
for (const skillFile of walk(quarantineSkillRoot, (path) => path.endsWith('/SKILL.md'))) {
  const directoryName = relative(quarantineSkillRoot, dirname(skillFile)).split('/').at(-1);
  const { metadata } = parseFrontmatter(skillFile);
  const label = relative(repoRoot, skillFile);
  if (!metadata?.name) {
    errors.push(`${label}: quarantined skill missing name`);
    continue;
  }
  if (metadata.name !== directoryName) {
    errors.push(`${label}: name '${metadata.name}' does not match directory '${directoryName}'`);
  }
  quarantinedSkills.set(metadata.name, { file: skillFile, metadata });
  quarantinedSkillNames.add(metadata.name);
}

function checkSkillReferences(path, content, options = {}) {
  const label = relative(repoRoot, path);
  const proseContent = content.replace(/^```[\s\S]*?^```/gm, '');
  for (const match of proseContent.matchAll(/\[skill:([a-z0-9-]+)]/g)) {
    if (!skills.has(match[1])) errors.push(`${label}: missing [skill:${match[1]}]`);
  }
  for (const match of proseContent.matchAll(/@\[skills\/([a-z0-9-]+)\]/g)) {
    if (!skills.has(match[1])) errors.push(`${label}: missing @[skills/${match[1]}]`);
  }
  for (const match of proseContent.matchAll(/\.agent\/skills\/([a-z0-9-]+)\/SKILL\.md/g)) {
    if (!skills.has(match[1])) errors.push(`${label}: missing skill path '${match[1]}'`);
  }
  if (options.checkQuarantined) {
    for (const qName of quarantinedSkillNames) {
      if (new RegExp(`\\[skill:${qName}\\]|@\\[skills/${qName}\\]|\\.agent/skills/${qName}(?:/|(?![A-Za-z0-9_-]))`).test(proseContent)) {
        errors.push(`${label}: references quarantined/removed skill '${qName}'`);
      }
    }
  }
  if (options.skillDir) {
    for (const match of content.matchAll(/`((?:scripts|resources|references|sub-skills)\/[A-Za-z0-9_.-][A-Za-z0-9_./-]*)`/g)) {
      const target = match[1].replace(/[.,:;)]+$/, '');
      if (/[*{}<>[\]]/.test(target)) continue;
      if (!existsSync(join(options.skillDir, target))) {
        errors.push(`${label}: missing skill-local path '${target}'`);
      }
    }
  }
  for (const match of proseContent.matchAll(/\[[^\]]*]\(([^)]+)\)/g)) {
    const target = match[1].split('#')[0].trim();
    if (!target || target.startsWith('#') || /^[a-z][a-z0-9+.-]*:/i.test(target) || target.startsWith('/')) continue;
    const resolved = resolve(dirname(path), target);
    if (!existsSync(resolved)) errors.push(`${label}: broken relative link '${match[1]}'`);
  }
}

for (const skillDirEntry of readdirSync(skillRoot, { withFileTypes: true })) {
  if (!skillDirEntry.isDirectory()) continue;
  const skillDir = join(skillRoot, skillDirEntry.name);
  for (const mdFile of walk(skillDir, (p) => p.endsWith('.md'))) {
    if (!existsSync(mdFile)) {
      errors.push(`${relative(repoRoot, mdFile)}: dangling symlink or unreadable markdown file`);
      continue;
    }
    const isTopSkill = mdFile === join(skillDir, 'SKILL.md');
    checkSkillReferences(mdFile, readFileSync(mdFile, 'utf8'), { skillDir, checkQuarantined: isTopSkill });
  }
}

const agents = new Map();
for (const agentFile of walk(agentRoot, (path) => path.endsWith('.md'))) {
  const { content, metadata } = parseFrontmatter(agentFile);
  const label = relative(repoRoot, agentFile);
  if (!metadata?.name || !metadata?.description) errors.push(`${label}: invalid agent frontmatter`);
  if (metadata?.name) agents.set(metadata.name, { file: agentFile, metadata });
  const declared = metadata?.skills?.split(',').map((name) => name.trim()).filter(Boolean) ?? [];
  for (const name of declared) {
    if (!skills.has(name)) errors.push(`${label}: declares missing skill '${name}'`);
  }
  checkSkillReferences(agentFile, content);
  const lines = content.split('\n').length;
  if (lines > 220) warnings.push(`${label}: ${lines} lines; specialist profiles should primarily route`);
}

for (const workflowFile of walk(workflowRoot, (path) => path.endsWith('.md'))) {
  checkSkillReferences(workflowFile, readFileSync(workflowFile, 'utf8'), { checkQuarantined: !workflowFile.endsWith('/README.md') });
}

const coveredSkills = new Set();
for (const evalFile of walk(evalRoot, (path) => path.endsWith('.json'))) {
  const label = relative(repoRoot, evalFile);
  let data;
  try {
    data = JSON.parse(readFileSync(evalFile, 'utf8'));
  } catch (error) {
    errors.push(`${label}: invalid JSON (${error.message})`);
    continue;
  }
  if (!Array.isArray(data.cases)) {
    errors.push(`${label}: cases must be an array`);
    continue;
  }
  for (const testCase of data.cases) {
    if (!testCase.id || !testCase.query || !Array.isArray(testCase.skills)) {
      errors.push(`${label}: each case needs id, query, and skills[]`);
      continue;
    }
    if (!Array.isArray(testCase.expected_behavior) || testCase.expected_behavior.length === 0) {
      errors.push(`${label}:${testCase.id}: expected_behavior must be non-empty`);
    }
    for (const name of testCase.skills) {
      coveredSkills.add(name);
      if (!skills.has(name)) errors.push(`${label}:${testCase.id}: missing skill '${name}'`);
    }
  }
}

for (const name of skills.keys()) {
  if (name.startsWith('cogain-') && !coveredSkills.has(name)) {
    errors.push(`.agent/evals: project skill '${name}' has no behavior case`);
  }
}

for (const ruleFile of walk(join(repoRoot, '.agent', 'rules'), (path) => path.endsWith('.md'))) {
  const chars = readFileSync(ruleFile, 'utf8').length;
  if (chars > 12_000) warnings.push(`${relative(repoRoot, ruleFile)}: ${chars} chars; consider progressive disclosure`);
}

const harnessLinks = isStandaloneKit ? [] : ['.agents/skills', '.codex/skills', '.claude/skills'];
for (const link of harnessLinks) {
  const path = join(repoRoot, link);
  if (!existsSync(path)) {
    errors.push(`${link}: missing harness skill link`);
    continue;
  }
  if (!lstatSync(path).isSymbolicLink()) warnings.push(`${link}: expected a symlink to canonical .agent/skills`);
  if (realpathSync(path) !== realpathSync(skillRoot)) errors.push(`${link}: does not resolve to .agent/skills`);
}

function readJson(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'));
  } catch (error) {
    errors.push(`${relative(repoRoot, path)}: invalid JSON (${error.message})`);
    return null;
  }
}

function validateAgentRegistry() {
  if (!existsSync(registryPath)) {
    errors.push('.agent/contracts/agent-registry.json: missing runtime agent registry');
    return;
  }

  const registry = readJson(registryPath);
  if (!registry) return;
  const supportedRegistryVersions = [2, 3];
  if (!supportedRegistryVersions.includes(registry.version) || !Array.isArray(registry.agents)) {
    errors.push(`.agent/contracts/agent-registry.json: version ${supportedRegistryVersions.join(' or ')} and agents[] are required`);
    return;
  }

  const registered = new Set();
  for (const entry of registry.agents) {
    if (!entry?.name || !entry.kind || !Array.isArray(entry.write_paths) || !Array.isArray(entry.tools)) {
      errors.push('.agent/contracts/agent-registry.json: each agent needs name, kind, write_paths[], and tools[]');
      continue;
    }
    if (registered.has(entry.name)) errors.push(`.agent/contracts/agent-registry.json: duplicate agent '${entry.name}'`);
    registered.add(entry.name);
    if (entry.profile !== null) {
      if (typeof entry.profile !== 'string' || !existsSync(join(repoRoot, entry.profile))) {
        errors.push(`${entry.name}: registry profile '${entry.profile}' does not exist`);
      } else {
        const profile = agents.get(entry.name);
        if (!profile) errors.push(`${entry.name}: registry entry has no matching agent frontmatter`);
      }
    }
    if (entry.kind === 'gate' && entry.write_paths.length > 0) {
      errors.push(`${entry.name}: gate agents must not declare write paths`);
    }
    if (entry.kind === 'control' && entry.write_paths.length > 0) {
      errors.push(`${entry.name}: control agents must not declare write paths`);
    }
  }

  for (const name of agents.keys()) {
    if (!registered.has(name)) errors.push(`${name}: agent profile is not registered in agent-registry.json`);
  }
}

function validateScriptMappings() {
  const mappingPath = join(skillRoot, 'clean-code', 'sub-skills', 'agent-script-mapping.md');
  if (!existsSync(mappingPath)) return;
  const content = readFileSync(mappingPath, 'utf8');
  for (const match of content.matchAll(/\.agent\/[A-Za-z0-9_./-]+/g)) {
    if (!existsSync(join(repoRoot, match[0]))) {
      errors.push(`${relative(repoRoot, mappingPath)}: missing script/path '${match[0]}'`);
    }
  }
}

function validateTaskManifestSchema() {
  if (!existsSync(manifestSchemaPath)) {
    errors.push('.agent/contracts/task-manifest.schema.json: missing task manifest schema');
    return;
  }
  const schema = readJson(manifestSchemaPath);
  if (!schema) return;
  const required = new Set(schema.required ?? []);
  for (const field of ['manifest_version', 'tier', 'task_id', 'slice_id', 'contract_ref', 'contract_version', 'contract_hash', 'lifecycle_hash', 'goal', 'mode', 'owner', 'independent_verification', 'allowed_paths', 'source_paths', 'acceptance_criteria', 'dependencies', 'validation_commands', 'stop_conditions']) {
    if (!required.has(field)) errors.push(`.agent/contracts/task-manifest.schema.json: required field '${field}' is missing`);
  }
  if (schema.properties?.manifest_version?.const !== 2) {
    errors.push('.agent/contracts/task-manifest.schema.json: manifest_version const must be 2; legacy manifests require migration');
  }
  if (schema.properties?.tier?.const !== 'governed') {
    errors.push('.agent/contracts/task-manifest.schema.json: tier const must be governed');
  }
  if (schema.properties?.independent_verification?.const !== true) {
    errors.push('.agent/contracts/task-manifest.schema.json: independent_verification const must be true');
  }
  const legacyPins = new Map();
  for (const overview of walk(join(repoRoot, '.agent', 'planning'), (file) => file.endsWith('/00-OVERVIEW.md'))) {
    if (!/^```(?:json[ \t]+)?task-lifecycle[ \t]*\r?$/m.test(readFileSync(overview, 'utf8'))) continue;
    const label = relative(repoRoot, overview);
    try {
      const lifecycle = readTaskLifecycle(repoRoot, label);
      for (const pin of readLegacyEvidence(repoRoot, lifecycle)) {
        if (legacyPins.has(pin.resolved_path)) {
          errors.push(`${label}: duplicate/conflicting legacy pin '${pin.path}' also owned by ${legacyPins.get(pin.resolved_path).overview}`);
        } else {
          legacyPins.set(pin.resolved_path, { ...pin, overview: label });
          warnings.push(`${pin.path}: historical-not-dispatchable; pinned by ${label}; ${pin.reason}`);
        }
      }
    } catch (error) {
      errors.push(`${label}: ${error.message}`);
    }
  }
  for (const path of walk(join(repoRoot, '.agent', 'task-manifests'), (file) => file.endsWith('.json'))) {
    const manifest = readJson(path);
    if (!manifest) continue;
    const label = relative(repoRoot, path);
    if (manifest.manifest_version !== 2) {
      if (!legacyPins.has(realpathSync(path))) errors.push(`${label}: legacy/unversioned manifest requires explicit hash-pinned historical-only classification or migration; not task-bound evidence`);
      continue;
    }
    try {
      validateContractSchema(manifest);
      const expected = deriveTaskManifest(readTaskContract(repoRoot, manifest.contract_ref));
      for (const key of Object.keys(expected)) {
        if (JSON.stringify(manifest[key]) !== JSON.stringify(expected[key])) {
          errors.push(`${label}: derived field '${key}' differs from canonical contract; regenerate when authorized`);
        }
      }
    } catch (error) {
      if (error.code === 'INACTIVE_CONTRACT') {
        const lifecyclePath = join(dirname(manifest.contract_ref), '00-OVERVIEW.md').replace(/\\/g, '/');
        const lifecycle = readTaskLifecycle(repoRoot, lifecyclePath);
        const canonicalLifecycle = JSON.stringify(lifecycle, (_, entry) =>
          entry && typeof entry === 'object' && !Array.isArray(entry)
            ? Object.fromEntries(Object.keys(entry).sort().map((k) => [k, entry[k]]))
            : entry
        );
        const expectedLifecycleHash = createHash('sha256').update(canonicalLifecycle).digest('hex');
        if (manifest.lifecycle_hash !== expectedLifecycleHash) {
          errors.push(`${label}: derived field 'lifecycle_hash' differs from canonical lifecycle; regenerate when authorized`);
        } else {
          warnings.push(`${label}: ${error.message}`);
        }
      } else {
        errors.push(`${label}: ${error.message}`);
      }
    }
  }
}

function validateContextBudget() {
  if (!existsSync(contextBudgetPath)) {
    errors.push('.agent/contracts/context-budget.json: missing context budget');
    return;
  }
  const budget = readJson(contextBudgetPath);
  if (!budget) return;
  if (budget.version !== 1 || !Array.isArray(budget.base_files) || !budget.profiles || !budget.limits) {
    errors.push('.agent/contracts/context-budget.json: version 1, base_files, profiles, and limits are required');
    return;
  }
  if (!Number.isFinite(budget.estimated_chars_per_token) || budget.estimated_chars_per_token <= 0) {
    errors.push('.agent/contracts/context-budget.json: estimated_chars_per_token must be positive');
  }
  const coreCodebaseFiles = isStandaloneKit ? [] : (budget.core_codebase_files ?? []);
  for (const path of [...budget.base_files, ...coreCodebaseFiles]) {
    if (!existsSync(join(repoRoot, path))) errors.push(`.agent/contracts/context-budget.json: missing '${path}'`);
  }
  for (const [name, profile] of Object.entries(budget.profiles)) {
    if (!profile?.file || !existsSync(join(repoRoot, profile.file))) {
      errors.push(`.agent/contracts/context-budget.json: profile '${name}' has no valid file`);
    }
    if (profile?.domain_rule && !existsSync(join(repoRoot, profile.domain_rule))) {
      errors.push(`.agent/contracts/context-budget.json: profile '${name}' has no valid domain_rule`);
    }
  }
  const bytes = (path) => statSync(join(repoRoot, path)).size;
  const sum = (paths) => paths.reduce((total, path) => total + bytes(path), 0);
  const entrypointBytes = sum(budget.base_files);
  if (entrypointBytes > budget.limits.entrypoint_max_bytes) {
    errors.push(`.agent/contracts/context-budget.json: entrypoint budget exceeded (${entrypointBytes} bytes)`);
  }
  for (const [name, profile] of Object.entries(budget.profiles)) {
    if (!existsSync(join(repoRoot, profile.file))) continue;
    const profileBytes = bytes(profile.file);
    if (profileBytes > budget.limits.profile_max_bytes) {
      errors.push(`.agent/contracts/context-budget.json: profile '${name}' budget exceeded (${profileBytes} bytes)`);
    }
    const estimated = (value) => Math.ceil(value / budget.estimated_chars_per_token);
    const autoGlobRules = [...new Set(profile.auto_glob_rules ?? (profile.domain_rule ? [profile.domain_rule] : []))];
    const fast = entrypointBytes + profileBytes;
    const standard = fast + (profile.domain_rule ? bytes(profile.domain_rule) : 0);
    const effectiveStandard = fast + sum(autoGlobRules);
    const governed = standard + sum(coreCodebaseFiles);
    if (estimated(fast) > budget.limits.fast_max_estimated_tokens) {
      errors.push(`.agent/contracts/context-budget.json: fast budget exceeded for '${name}'`);
    }
    if (estimated(standard) > budget.limits.standard_max_estimated_tokens) {
      errors.push(`.agent/contracts/context-budget.json: standard budget exceeded for '${name}'`);
    }
    if (
      Number.isFinite(budget.limits.effective_standard_max_estimated_tokens) &&
      estimated(effectiveStandard) > budget.limits.effective_standard_max_estimated_tokens
    ) {
      errors.push(`.agent/contracts/context-budget.json: effective-standard budget exceeded for '${name}' (${estimated(effectiveStandard)} > ${budget.limits.effective_standard_max_estimated_tokens})`);
    }
    if (estimated(governed) > budget.limits.governed_core_max_estimated_tokens) {
      errors.push(`.agent/contracts/context-budget.json: governed-core budget exceeded for '${name}'`);
    }
  }
}

function validateMetricsSchema() {
  if (!existsSync(metricsSchemaPath)) {
    errors.push('.agent/contracts/agent-run-metrics.schema.json: missing runtime metrics schema');
    return;
  }
  const schema = readJson(metricsSchemaPath);
  const required = new Set(schema?.required ?? []);
  for (const field of ['task_id', 'tier', 'owner', 'files_read', 'tool_calls', 'validation_status']) {
    if (!required.has(field)) errors.push(`.agent/contracts/agent-run-metrics.schema.json: required field '${field}' is missing`);
  }
}

function validateContextPolicy() {
  const entry = join(repoRoot, 'AGENTS.md');
  const content = readFileSync(entry, 'utf8');
  for (const staleMarker of ['Available Skills (', 'Available commands (', 'four mandatory `.planning/codebase/`']) {
    if (content.includes(staleMarker)) errors.push(`AGENTS.md: stale context policy '${staleMarker}'`);
  }
  for (const profile of agents.values()) {
    const content = readFileSync(profile.file, 'utf8');
    if (content.includes('four mandatory `.planning/codebase/`')) {
      errors.push(`${relative(repoRoot, profile.file)}: must not preload four codebase documents`);
    }
  }
}

validateAgentRegistry();
validateScriptMappings();
validateTaskManifestSchema();
validateContextBudget();
validateMetricsSchema();
validateContextPolicy();

function validateSkillGovernance() {
  if (!existsSync(governancePath)) {
    errors.push('.agent/knowledge/skill-governance.json: missing skill governance manifest');
    return null;
  }

  const governance = readJson(governancePath);
  if (!governance) return null;

  if (governance.schemaVersion !== 1) {
    errors.push('.agent/knowledge/skill-governance.json: schemaVersion must be 1');
  }
  if (!Array.isArray(governance.quarantinedSkills)) {
    errors.push('.agent/knowledge/skill-governance.json: quarantinedSkills must be an array');
    return governance;
  }

  const listed = new Set();
  for (const record of governance.quarantinedSkills) {
    if (!record?.name || !record?.reason || !record?.ownerAfterCleanup) {
      errors.push('.agent/knowledge/skill-governance.json: each quarantined skill needs name, reason, and ownerAfterCleanup');
      continue;
    }
    listed.add(record.name);
    if (skills.has(record.name)) {
      errors.push(`${record.name}: quarantined skill is still active under .agent/skills`);
    }
  }

  for (const name of quarantinedSkills.keys()) {
    if (!listed.has(name)) {
      errors.push(`${name}: quarantined on disk but missing from skill-governance.json`);
    }
  }

  const allowedTrustTiers = new Set(['T0', 'T1', 'T2', 'T3', 'T4']);
  for (const source of governance.sourceTiers ?? []) {
    if (!allowedTrustTiers.has(source.tier) || !source.permission) {
      errors.push('.agent/knowledge/skill-governance.json: each source tier needs tier T0-T4 and permission');
    }
  }

  if (!governance.crawlPolicy?.publishGate) {
    errors.push('.agent/knowledge/skill-governance.json: crawlPolicy.publishGate is required');
  }
  if (!governance.evalCadence?.skillOrModelChange) {
    errors.push('.agent/knowledge/skill-governance.json: evalCadence.skillOrModelChange is required');
  }

  return governance;
}

const governance = validateSkillGovernance();

function validateGuardFixturesAndAllowlist() {
  const fixturesPath = join(repoRoot, '.agent', 'evals', 'guard-fixtures.json');
  if (!existsSync(fixturesPath)) {
    errors.push('.agent/evals/guard-fixtures.json: missing boundary guard regression fixtures');
  } else {
    const data = readJson(fixturesPath);
    if (!data || !Array.isArray(data.cases) || data.cases.length === 0) {
      errors.push('.agent/evals/guard-fixtures.json: cases[] must be a non-empty array');
    } else {
      for (const testCase of data.cases) {
        if (!testCase?.id || !testCase?.payload || !testCase?.expected_decision) {
          errors.push('.agent/evals/guard-fixtures.json: each case needs id, payload, and expected_decision');
          continue;
        }
        if (isStandaloneKit && testCase.options?.checkFs && testCase.expected_decision === 'allow') {
          continue;
        }
        const res = evaluateBoundaryPayload(testCase.payload, {
          root: repoRoot,
          ...(testCase.options || {}),
          sandbox: true,
        });
        if (res.decision !== testCase.expected_decision) {
          errors.push(
            `.agent/evals/guard-fixtures.json:${testCase.id}: expected '${testCase.expected_decision}', got '${res.decision}' (${res.rule || 'none'})`
          );
        } else if (testCase.expected_rule && res.rule !== testCase.expected_rule) {
          errors.push(
            `.agent/evals/guard-fixtures.json:${testCase.id}: expected rule '${testCase.expected_rule}', got '${res.rule || 'none'}'`
          );
        }
      }
    }
  }

  const registry = existsSync(registryPath) ? readJson(registryPath) : null;
  if (registry) {
    const allowlist = registry.enforcement?.allowlist;
    if (!Array.isArray(allowlist)) {
      errors.push('.agent/contracts/agent-registry.json: enforcement.allowlist must be an array');
      return;
    }
    const now = Date.now();
    for (const entry of allowlist) {
      if (
        !entry?.id ||
        !entry?.rule_id ||
        !Array.isArray(entry?.path_globs) ||
        entry.path_globs.length === 0 ||
        !entry?.owner ||
        !entry?.reason ||
        !entry?.expires_at
      ) {
        errors.push('.agent/contracts/agent-registry.json: allowlist entry missing required fields (id, rule_id, path_globs, owner, reason, expires_at)');
        continue;
      }
      const expiresMs = Date.parse(entry.expires_at);
      if (!/^\d{4}-\d{2}-\d{2}$/.test(entry.expires_at) || !Number.isFinite(expiresMs)) {
        errors.push(`.agent/contracts/agent-registry.json: allowlist '${entry.id}' has invalid expires_at '${entry.expires_at}' (expected YYYY-MM-DD)`);
      } else if (expiresMs < now) {
        errors.push(`.agent/contracts/agent-registry.json: allowlist '${entry.id}' (${entry.rule_id}) expired on ${entry.expires_at}`);
      }
    }
  }
}

function validateDocHygieneAndExemplars() {
  const docDirs = [join(repoRoot, '.agent', 'rules'), join(repoRoot, '.planning', 'codebase')];
  for (const dir of docDirs) {
    for (const mdFile of walk(dir, (path) => path.endsWith('.md'))) {
      const content = readFileSync(mdFile, 'utf8');
      const label = relative(repoRoot, mdFile);
      for (const match of content.matchAll(/\[[^\]]*]\(([^)]+)\)/g)) {
        const target = match[1].split('#')[0].trim();
        if (!target || target.startsWith('#') || /^[a-z][a-z0-9+.-]*:/i.test(target) || target.startsWith('/')) continue;
        const resolved = resolve(dirname(mdFile), target);
        if (!existsSync(resolved)) errors.push(`${label}: broken relative link '${match[1]}'`);
      }
    }
  }

  const exemplarsPath = join(contractRoot, 'archetype-exemplars.json');
  if (existsSync(exemplarsPath)) {
    const exemplars = readJson(exemplarsPath);
    if (exemplars) {
      if (exemplars.version !== 1) {
        errors.push('.agent/contracts/archetype-exemplars.json: version must be 1');
      }
      const checkList = (owner, list) => {
        if (isStandaloneKit || !Array.isArray(list)) return;
        for (const p of list) {
          if (typeof p !== 'string' || !p.trim() || !existsSync(join(repoRoot, p))) {
            errors.push(`.agent/contracts/archetype-exemplars.json: missing exemplar path '${p}' in ${owner}`);
          }
        }
      };
      checkList('backend_exemplars', exemplars.backend_exemplars);
      checkList('frontend_exemplars', exemplars.frontend_exemplars);
      if (exemplars.archetypes && typeof exemplars.archetypes === 'object') {
        for (const [name, arch] of Object.entries(exemplars.archetypes)) {
          checkList(`${name}.backend_exemplars`, arch?.backend_exemplars);
          checkList(`${name}.frontend_exemplars`, arch?.frontend_exemplars);
        }
      }
    }
  }

  const forbiddenArtifacts = [
    'OPINIONS.md',
    '.agent/.shared',
    '.agent/reports/artifacts',
    '.agent/START_HERE.md',
    '.agent/START_HERE.vi.md',
    '.agent/ARCHITECTURE.vi.md',
    'docs/AGENTS_GUIDE.vi.md',
  ];
  for (const item of forbiddenArtifacts) {
    if (existsSync(join(repoRoot, item))) {
      errors.push(`doc hygiene: forbidden stale artifact '${item}' still exists on disk`);
    }
  }
}

function validateLspCircuitAndSlnf() {
  const tmpDir = mkdtempSync(join(tmpdir(), 'cogain-lsp-circuit-'));
  const circuitFile = join(tmpDir, 'lsp-circuit.json');
  try {
    if (inferLspLanguage({ file_path: 'backend/src/Sample.cs' }) !== 'csharp') {
      errors.push('lsp-circuit: inferLspLanguage failed to detect csharp from .cs');
    }
    if (inferLspLanguage({ Arguments: { path: 'frontend/web/src/App.tsx' } }) !== 'typescript') {
      errors.push('lsp-circuit: inferLspLanguage failed to detect typescript from nested Arguments');
    }
    if (inferLspLanguage({}) !== 'general') {
      errors.push('lsp-circuit: inferLspLanguage should fallback to general');
    }
    if (
      !isLspToolCall('call_mcp_tool', { ServerName: 'lsp', ToolName: 'get_diagnostics' }) ||
      !isLspToolCall('mcp__lsp__get_diagnostics', {}) ||
      isLspToolCall('mcp_filesystem_read_file', {})
    ) {
      errors.push('lsp-circuit: isLspToolCall matching failed');
    }
    if (
      !isLspFailureOrTimeout({ error: 'Request timed out' }) ||
      !isLspFailureOrTimeout({ tool_response: 'deadline exceeded' }) ||
      isLspFailureOrTimeout({ toolResult: 'No diagnostics' })
    ) {
      errors.push('lsp-circuit: isLspFailureOrTimeout detection failed');
    }

    const t0 = 1_700_000_000_000;
    const initial = checkLspCircuit(repoRoot, 'csharp', { circuitFile, now: t0 });
    if (!initial.allowed || initial.state !== 'CLOSED') {
      errors.push(`lsp-circuit: expected initial CLOSED/allowed, got ${JSON.stringify(initial)}`);
    }

    recordLspOutcome(repoRoot, 'csharp', { failed: true, errorText: 'timed out' }, { circuitFile, now: t0, sandbox: true });

    const startMs = performance.now();
    const blocked = checkLspCircuit(repoRoot, 'csharp', { circuitFile, now: t0 + 1000 });
    const elapsedMs = performance.now() - startMs;
    if (blocked.allowed || blocked.state !== 'OPEN' || !blocked.reason?.includes('[lsp-circuit-open]')) {
      errors.push(`lsp-circuit: expected OPEN block for csharp, got ${JSON.stringify(blocked)}`);
    }
    if (elapsedMs >= 50) {
      errors.push(`lsp-circuit: OPEN check too slow (${elapsedMs.toFixed(2)}ms)`);
    }

    const tsCheck = checkLspCircuit(repoRoot, 'typescript', { circuitFile, now: t0 + 1000 });
    if (!tsCheck.allowed || tsCheck.state !== 'CLOSED') {
      errors.push(`lsp-circuit: csharp OPEN must not block typescript, got ${JSON.stringify(tsCheck)}`);
    }

    const halfOpen = checkLspCircuit(repoRoot, 'csharp', { circuitFile, now: t0 + LSP_CIRCUIT_TTL_MS + 1 });
    if (!halfOpen.allowed || halfOpen.state !== 'HALF_OPEN') {
      errors.push(`lsp-circuit: expected HALF_OPEN probe after TTL expiry, got ${JSON.stringify(halfOpen)}`);
    }

    const parallelDuringProbe = checkLspCircuit(repoRoot, 'csharp', { circuitFile, now: t0 + LSP_CIRCUIT_TTL_MS + 10 });
    if (parallelDuringProbe.allowed) {
      errors.push('lsp-circuit: parallel call during HALF_OPEN probe must be blocked');
    }

    recordLspOutcome(repoRoot, 'csharp', { failed: false }, { circuitFile, now: t0 + LSP_CIRCUIT_TTL_MS + 50, sandbox: true });
    const recovered = checkLspCircuit(repoRoot, 'csharp', { circuitFile, now: t0 + LSP_CIRCUIT_TTL_MS + 100 });
    if (!recovered.allowed || recovered.state !== 'CLOSED') {
      errors.push(`lsp-circuit: expected CLOSED after successful probe, got ${JSON.stringify(recovered)}`);
    }
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }

  const slnfPath = join(repoRoot, 'backend', 'Cogain.Lsp.slnf');
  if (existsSync(slnfPath)) {
    const slnf = readJson(slnfPath);
    if (slnf) {
      if (slnf.solution?.path !== 'CogainSolution.sln') {
        errors.push(`backend/Cogain.Lsp.slnf: solution.path must be 'CogainSolution.sln' (got '${slnf.solution?.path}')`);
      }
      if (!Array.isArray(slnf.solution?.projects) || slnf.solution.projects.length === 0) {
        errors.push('backend/Cogain.Lsp.slnf: solution.projects must be a non-empty array');
      } else {
        for (const proj of slnf.solution.projects) {
          if (typeof proj !== 'string' || !proj.trim()) {
            errors.push('backend/Cogain.Lsp.slnf: empty or non-string project entry');
            continue;
          }
          if (/\.Migrations\.csproj$/i.test(proj)) {
            errors.push(`backend/Cogain.Lsp.slnf: must exclude migration project '${proj}'`);
          }
          const normalized = proj.replace(/\\/g, '/');
          if (!existsSync(join(repoRoot, 'backend', normalized))) {
            errors.push(`backend/Cogain.Lsp.slnf: missing project path 'backend/${normalized}'`);
          }
        }
      }
    }
  }
}

function validateMultiHarnessAgentConfigs() {
  const agyAgentDir = join(repoRoot, '.agent', 'harness', 'agy', 'agents');
  const validAgyModels = new Set(['inherit', 'pro', 'flash', 'flash_lite']);
  const bannedAgyTools = [
    'call_mcp_tool',
    'view_file',
    'grep_search',
    'find_by_name',
    'list_dir',
    'write_to_file',
    'replace_file_content',
    'multi_replace_file_content',
  ];

  for (const agyFile of walk(agyAgentDir, (p) => p.endsWith('.md'))) {
    const { metadata } = parseFrontmatter(agyFile);
    const label = relative(repoRoot, agyFile);
    if (!metadata?.name || !metadata?.description) {
      errors.push(`${label}: invalid AGY agent frontmatter`);
      continue;
    }
    if (metadata.subagent !== 'true') {
      errors.push(`${label}: AGY subagent profile must set 'subagent: true'`);
    }
    if (metadata.model && !validAgyModels.has(metadata.model)) {
      errors.push(`${label}: invalid AGY model '${metadata.model}' (allowed: inherit, pro, flash, flash_lite)`);
    }
    if (metadata.tools) {
      for (const banned of bannedAgyTools) {
        if (new RegExp(`\\b${banned}\\b`).test(metadata.tools)) {
          errors.push(
            `${label}: forbidden surface-specific tool '${banned}' in AGY frontmatter tools (breaks Antigravity CLI or App executor)`
          );
        }
      }
    }
  }

  const ompConfigPath = join(repoRoot, '.agent', 'harness', 'omp', 'config.yml');
  const ompAgentDir = join(repoRoot, '.agent', 'harness', 'omp', 'agents');
  if (existsSync(ompConfigPath) && existsSync(ompAgentDir)) {
    const ompConfig = readFileSync(ompConfigPath, 'utf8');
    const modelRolesSection = ompConfig.match(/^modelRoles:\s*\n((?:  [a-zA-Z0-9_-]+:.*\n)+)/m)?.[1] ?? '';
    const definedModelRoles = new Set(['task']);
    for (const m of modelRolesSection.matchAll(/^  ([a-zA-Z0-9_-]+):/gm)) {
      definedModelRoles.add(m[1]);
    }
    const advisorSection = ompConfig.match(/^  agentAdvisor:\s*\n((?:    [a-zA-Z0-9_-]+:.*\n)+)/m)?.[1] ?? '';
    const advisorConfigured = new Set();
    for (const m of advisorSection.matchAll(/^    ([a-zA-Z0-9_-]+):/gm)) {
      advisorConfigured.add(m[1]);
    }

    for (const ompFile of walk(ompAgentDir, (p) => p.endsWith('.md'))) {
      const { metadata } = parseFrontmatter(ompFile);
      const label = relative(repoRoot, ompFile);
      if (!metadata?.name) continue;
      if (metadata.model?.startsWith('@')) {
        const roleRef = metadata.model.slice(1);
        if (!definedModelRoles.has(roleRef)) {
          errors.push(`${label}: OMP model role '@${roleRef}' is not defined under modelRoles in omp/config.yml`);
        }
      }
      if (!advisorConfigured.has(metadata.name)) {
        errors.push(`${label}: agent '${metadata.name}' missing explicit entry under task.agentAdvisor in omp/config.yml`);
      }
    }
  }
}

function validateAutonomousContinuationGate() {
  const tmpDir = mkdtempSync(join(tmpdir(), 'cogain-stop-gate-'));
  const stateFile = join(tmpDir, 'session.json');
  const planRel = '.agent/planning/2026-11-22-test-plan';
  const planAbs = join(tmpDir, planRel);
  try {
    mkdirSync(planAbs, { recursive: true });
    writeFileSync(
      join(planAbs, '00-OVERVIEW.md'),
      '# Test Plan\n\n```json task-lifecycle\n{"task_id":"task-01","status":"active","blocker":null,"next_action":"Run s1","owner":"orchestrator","contract_versions":{"TASK-01-a":1,"TASK-02-b":1},"source_snapshot":null,"superseded_by":null,"archived":false}\n```\n'
    );
    writeFileSync(
      join(planAbs, 'TASK-01-a.md'),
      '```json task-contract\n{"mode":"implementation","slice_id":"s1"}\n```\n'
    );
    writeFileSync(
      join(planAbs, 'TASK-02-b.md'),
      '```json task-contract\n{"mode":"implementation","slice_id":"s2"}\n```\n'
    );

    const opts = { stateFile, sandbox: true, now: 1_700_000_000_000 };

    // 1. Phiên hỏi đáp thường (chưa arm) -> allow stop ngay
    const qaRes = evaluateMainStopGate(tmpDir, 's-qa', {}, opts);
    if (qaRes.decision !== 'allow') {
      errors.push(`stop-gate: unarmed Q&A session must allow stop, got ${JSON.stringify(qaRes)}`);
    }

    // 1b. Tuyên bố PASS phải qua validator thật, kể cả phiên chưa arm hoặc đã mở cầu chì.
    const invalidUiPass = evaluateMainStopGate(
      tmpDir,
      's-ui-pass',
      {
        lastAssistantText: [
          'UI_GATE: PASS',
          'UI_PLAN: .agent/reports/ui-evidence/missing/plan.json',
          'UI_EVIDENCE: .agent/reports/ui-evidence/missing/evidence.json',
          'UI_REVIEW: .agent/reports/ui-evidence/missing/review.json',
        ].join('\n'),
      },
      opts
    );
    if (invalidUiPass.decision !== 'block' || !invalidUiPass.reason?.includes('[ui-evidence-gate]')) {
      errors.push(`stop-gate: an unvalidated UI_GATE PASS must block, got ${JSON.stringify(invalidUiPass)}`);
    }
    const fencedUiExample = evaluateMainStopGate(
      tmpDir,
      's-ui-example',
      { lastAssistantText: '```text\nUI_GATE: PASS\n```' },
      opts
    );
    if (fencedUiExample.decision !== 'allow') {
      errors.push(`stop-gate: fenced UI_GATE example must not be treated as a claim, got ${JSON.stringify(fencedUiExample)}`);
    }

    // 2. Arm kế hoạch 2 TASK -> chặn dừng non lần 1
    armSessionContinuation(tmpDir, 's-main', { planDir: planRel }, opts);
    const stop1 = evaluateMainStopGate(tmpDir, 's-main', { lastAssistantText: 'Đã xong bước chuẩn bị.' }, opts);
    if (stop1.decision !== 'block' || !stop1.reason?.includes('[autonomous-continuation 1/')) {
      errors.push(`stop-gate: armed plan should block premature stop #1, got ${JSON.stringify(stop1)}`);
    }

    // 3. Có tiến triển thật (hoàn tất TASK-01) -> tiếp tục giữ nhịp sang TASK-02 và reset noProgressStreak
    recordSessionSliceCompleted(tmpDir, 's-main', `${planRel}/TASK-01-a.md`, opts);
    const stop2 = evaluateMainStopGate(tmpDir, 's-main', { lastAssistantText: 'Đã xong TASK-01.' }, opts);
    if (stop2.decision !== 'block' || !stop2.reason?.includes('TASK-02-b.md')) {
      errors.push(`stop-gate: after TASK-01 progress, should continue to TASK-02, got ${JSON.stringify(stop2)}`);
    }

    // 4. Không có tiến triển 2 lần liên tiếp -> ngắt cầu chì chống lặp vô hạn (allow stop)
    const noProg1 = evaluateMainStopGate(tmpDir, 's-main', { lastAssistantText: 'Vẫn đang kẹt.' }, opts);
    if (noProg1.decision !== 'block') {
      errors.push(`stop-gate: first zero-progress strike should warn once more, got ${JSON.stringify(noProg1)}`);
    }
    const noProg2 = evaluateMainStopGate(tmpDir, 's-main', { lastAssistantText: 'Vẫn đang kẹt.' }, opts);
    if (noProg2.decision !== 'allow') {
      errors.push(`stop-gate: second consecutive zero-progress strike must trip circuit and allow stop, got ${JSON.stringify(noProg2)}`);
    }

    const trippedUiPass = evaluateMainStopGate(
      tmpDir,
      's-main',
      {
        lastAssistantText: [
          'UI_GATE: PASS',
          'UI_PLAN: .agent/reports/ui-evidence/missing/plan.json',
          'UI_EVIDENCE: .agent/reports/ui-evidence/missing/evidence.json',
          'UI_REVIEW: .agent/reports/ui-evidence/missing/review.json',
        ].join('\n'),
      },
      opts
    );
    if (trippedUiPass.decision !== 'block') {
      errors.push(`stop-gate: invalid UI_GATE PASS must block even after continuation trips, got ${JSON.stringify(trippedUiPass)}`);
    }

    // 5. Reset lượt user mới + toàn bộ nhánh còn lại vướng Vùng Đỏ -> allow stop
    resetSessionTurnCounters(tmpDir, 's-main', { userPrompt: 'làm tiếp' }, opts);
    const redZoneStop = evaluateMainStopGate(
      tmpDir,
      's-main',
      {
        lastAssistantText:
          '## Hộp thư Quyết định\nCần chốt công thức giá vốn; toàn bộ nhánh còn lại đều vướng quyết định này.',
      },
      opts
    );
    if (redZoneStop.decision !== 'allow') {
      errors.push(`stop-gate: all-blocked Red-Zone must allow stop, got ${JSON.stringify(redZoneStop)}`);
    }

    // 6. 3 lỗi quota/429 liên tiếp -> ngắt cầu chì hạ tầng
    const errStateFile = join(tmpDir, 'err-session.json');
    const errOpts = { stateFile: errStateFile, sandbox: true, now: 1_700_000_000_000 };
    updateSessionTodoState(tmpDir, 's-err', { openCount: 2, completedCount: 0, sample: ['Build', 'Test'] }, errOpts);
    recordSessionToolOutcome(tmpDir, 's-err', { failed: true, errorText: 'HTTP 429 rate_limit exceeded' }, errOpts);
    recordSessionToolOutcome(tmpDir, 's-err', { failed: true, errorText: 'HTTP 429 rate_limit exceeded' }, errOpts);
    recordSessionToolOutcome(tmpDir, 's-err', { failed: true, errorText: 'insufficient_quota' }, errOpts);
    const quotaStop = evaluateMainStopGate(tmpDir, 's-err', {}, errOpts);
    if (quotaStop.decision !== 'allow') {
      errors.push(`stop-gate: 3 consecutive quota/429 errors must trip circuit and allow stop, got ${JSON.stringify(quotaStop)}`);
    }

    // 7. User chủ động yêu cầu dừng -> hủy arm và cho dừng ngay
    const userStopFile = join(tmpDir, 'user-stop.json');
    const userStopOpts = { stateFile: userStopFile, sandbox: true, now: 1_700_000_000_000 };
    updateSessionTodoState(tmpDir, 's-user', { openCount: 3, completedCount: 1, sample: ['Slice 2'] }, userStopOpts);
    const usrStop = evaluateMainStopGate(
      tmpDir,
      's-user',
      { lastUserText: 'có lẽ nên dừng do tôi mở phiên khác' },
      userStopOpts
    );
    if (usrStop.decision !== 'allow') {
      errors.push(`stop-gate: explicit user stop intent must allow stop, got ${JSON.stringify(usrStop)}`);
    }

    // 7b. Kiểm tra fullyIdle=false (chờ worker nền) và fullyIdle=true khi còn inFlightSlices chưa tick [x]
    const inFlightFile = join(tmpDir, 'inflight.json');
    const inFlightOpts = { stateFile: inFlightFile, sandbox: true, now: 1_700_000_000_000 };
    armSessionContinuation(tmpDir, 's-flight', { planDir: planRel }, inFlightOpts);
    const waitBg = evaluateMainStopGate(
      tmpDir,
      's-flight',
      {
        dispatchedRefs: [`${planRel}/TASK-01-a.md`, `${planRel}/TASK-02-b.md`],
        completedRefs: [],
        fullyIdle: false,
      },
      inFlightOpts
    );
    if (waitBg.decision !== 'allow') {
      errors.push(`stop-gate: fullyIdle=false must allow waiting for background workers, got ${JSON.stringify(waitBg)}`);
    }
    const reviewReminder = evaluateMainStopGate(
      tmpDir,
      's-flight',
      {
        dispatchedRefs: [`${planRel}/TASK-01-a.md`, `${planRel}/TASK-02-b.md`],
        completedRefs: [],
        fullyIdle: true,
      },
      inFlightOpts
    );
    if (reviewReminder.decision !== 'block') {
      errors.push(`stop-gate: fullyIdle=true with unchecked inFlightSlices must remind once, got ${JSON.stringify(reviewReminder)}`);
    }
    const afterReminder = evaluateMainStopGate(
      tmpDir,
      's-flight',
      {
        dispatchedRefs: [`${planRel}/TASK-01-a.md`, `${planRel}/TASK-02-b.md`],
        completedRefs: [],
        fullyIdle: true,
      },
      inFlightOpts
    );
    if (afterReminder.decision !== 'allow') {
      errors.push(`stop-gate: repeated stop after inFlight reminder must allow, got ${JSON.stringify(afterReminder)}`);
    }

    // 8. Kiểm tra chốt chặn OMP workflow-context.ts, config.yml, guard-guessed-code.md & dispatch-contract.mjs
    const wfHookPath = join(repoRoot, '.agent', 'harness', 'omp', 'hooks', 'pre', 'workflow-context.ts');
    if (existsSync(wfHookPath)) {
      const wfSrc = readFileSync(wfHookPath, 'utf8');
      for (const requiredToken of [
        '[non-blocking-queue]',
        '[handle-retirement-cap]',
        '[audit-loop-cap]',
        'MAX_REWORK_CONTINUATIONS_PER_HANDLE = 3',
        'MAX_AUDIT_WAVES_PER_USER_TURN = 2',
        'AI_RULES.md §8',
      ]) {
        if (!wfSrc.includes(requiredToken)) {
          errors.push(`.agent/harness/omp/hooks/pre/workflow-context.ts: missing required guard token '${requiredToken}'`);
        }
      }
    }
    const ompCfgPath = join(repoRoot, '.agent', 'harness', 'omp', 'config.yml');
    if (existsSync(ompCfgPath)) {
      const ompCfgSrc = readFileSync(ompCfgPath, 'utf8');
      if (!/^\s*verifier:\s*["']?@gate["']?\s*$/m.test(ompCfgSrc)) {
        errors.push('.agent/harness/omp/config.yml: verifier must map to "@gate" to avoid saturating main Anthropic pool');
      }
      if (!/^\s*modelFallback:\s*true\s*$/m.test(ompCfgSrc) || !/^\s*gate:\s*$/m.test(ompCfgSrc) || !/^\s*advisor:\s*$/m.test(ompCfgSrc)) {
        errors.push('.agent/harness/omp/config.yml: retry must enable modelFallback: true and define advisor/gate fallbackChains');
      }
    }
    const guessedRulePath = join(repoRoot, '.agent', 'rules', 'guard-guessed-code.md');
    if (existsSync(guessedRulePath)) {
      const guessedSrc = readFileSync(guessedRulePath, 'utf8');
      if (guessedSrc.includes('tool:apply_patch')) {
        errors.push('.agent/rules/guard-guessed-code.md: must not bind TTSR to tool:apply_patch (aborts diff context/deleted lines)');
      }
    }

    // 9. Kiểm tra prepareDispatchAssignment chấp nhận ghi chú ngắn đi kèm contract_ref và dung sai lệch 1 dòng cuối tệp
    mkdirSync(join(tmpDir, '.git'), { recursive: true });
    mkdirSync(join(tmpDir, 'backend', 'src'), { recursive: true });
    writeFileSync(join(tmpDir, 'backend', 'src', 'Sample.cs'), 'public class Sample\n{\n}\n');
    const dcContract = {
      task_id: 'task-01',
      slice_id: 'TASK-01-a',
      contract_version: 1,
      lifecycle_ref: `${planRel}/00-OVERVIEW.md`,
      goal: 'Test dispatch preparation',
      mode: 'implementation',
      owner: 'backend-specialist',
      allowed_paths: ['backend/src/Sample.cs'],
      source_paths: ['backend/src/Sample.cs'],
      acceptance: ['Sample compiles cleanly'],
      dependencies: [],
      permitted_checks: [],
      stop_conditions: ['Stop on out-of-scope dependency'],
      execution: {
        changes: [
          {
            file: 'backend/src/Sample.cs',
            instruction: 'Keep Sample intact',
            evidence: ['backend/src/Sample.cs:1-4'],
            mapping: null,
          },
        ],
      },
    };
    writeFileSync(join(planAbs, 'TASK-01-a.md'), `\`\`\`json task-contract\n${JSON.stringify(dcContract, null, 2)}\n\`\`\`\n`);
    const expandedBrief = prepareDispatchAssignment(
      tmpDir,
      `contract_ref: ${planRel}/TASK-01-a.md\ncontract_version: 1\n\nLưu ý giữ nguyên chữ ký.`
    );
    if (!expandedBrief.includes('```json dispatch-contract') || !expandedBrief.includes('Lưu ý giữ nguyên chữ ký.')) {
      errors.push('dispatch-contract: prepareDispatchAssignment failed to expand contract_ref accompanied by a short note');
    }
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

validateGuardFixturesAndAllowlist();
validateDocHygieneAndExemplars();
validateLspCircuitAndSlnf();
validateMultiHarnessAgentConfigs();
validateAutonomousContinuationGate();
await validateUiEvidenceFixtures();

async function validateUiEvidenceFixtures() {
  const tmpRoot = mkdtempSync(join(tmpdir(), 'cogain-ui-evidence-repo-'));
  try {
    const appRoot = join(tmpRoot, 'frontend', 'bizdoc');
    const appSrc = join(appRoot, 'src');
    const appPublic = join(appRoot, 'public');
    const shared = join(tmpRoot, 'frontend', 'shared');
    const evidenceRoot = join(tmpRoot, '.agent', 'reports', 'ui-evidence');
    mkdirSync(appSrc, { recursive: true });
    mkdirSync(appPublic, { recursive: true });
    mkdirSync(shared, { recursive: true });
    mkdirSync(evidenceRoot, { recursive: true });
    writeFileSync(join(tmpRoot, 'package.json'), '{"name":"ui-evidence-fixture","private":true}\n');
    writeFileSync(join(tmpRoot, 'package-lock.json'), '{"name":"ui-evidence-fixture","lockfileVersion":3}\n');
    writeFileSync(join(appRoot, 'package.json'), '{"name":"bizdoc-fixture","private":true}\n');
    writeFileSync(join(appRoot, 'index.html'), '<html><body><div id="root"></div></body></html>\n');
    writeFileSync(join(appRoot, 'vite.config.ts'), 'export default {};\n');
    const sourceFile = join(appSrc, 'main.tsx');
    writeFileSync(sourceFile, 'export const fixture = "original";\n');
    writeFileSync(join(shared, 'shared.ts'), 'export const sharedFixture = true;\n');
    const { computeUiSourceIdentity, digestUiEvidence, validateUiEvidenceFiles } = await import('./validate-ui-evidence.mjs');
    const sourcePaths = [
      'frontend/bizdoc/src', 'frontend/shared', 'frontend/bizdoc/public',
      'package.json', 'package-lock.json', 'frontend/bizdoc/package.json',
      'frontend/bizdoc/index.html', 'frontend/bizdoc/vite.config.ts',
    ];
    const image = createPng(320, 240, 31);
    writeFileSync(join(appPublic, 'brand.png'), image);
    execFileSync('git', ['init', '-q'], { cwd: tmpRoot, timeout: 5000 });
    const identity = computeUiSourceIdentity(tmpRoot, sourcePaths);
    const now = new Date().toISOString();
    const imageDigest = digestUiEvidence(image);
    const plan = {
      kind: 'plan', version: 2, app: 'bizdoc', base_url: 'http://127.0.0.1:3003',
      routes: [{ path: '/items', state: 'normal', ready_selector: 'main', dataset_confirmation: '[data-ready]' }],
      viewports: [{ width: 320, height: 240 }],
      data: { mode: 'existing', provenance: 'Existing local development data' },
      source_paths: identity.source_paths, implementer: 'implementer',
    };
    const evidence = {
      kind: 'capture', version: 2, plan_digest: digestUiEvidence(plan),
      source_before: identity, source_after: identity, base_url: plan.base_url, data_mode: 'existing',
      fixture_fulfillments: 0, captured_at: now,
      captures: [{
        route: '/items', state: 'normal', viewport: plan.viewports[0], actual_url: `${plan.base_url}/items`,
        captured_at: now, image: 'target.png', image_digest: imageDigest, image_width: 320, image_height: 240,
        confirmed_errors: [], review_signals: [], unmet_preconditions: [],
      }],
      runtime_errors: { consoleCounts: {}, serverErrors: [] }, unmet_preconditions: [],
    };
    const review = {
      kind: 'review', version: 2, plan_digest: evidence.plan_digest,
      evidence_digest: digestUiEvidence(evidence), reviewer: 'independent-reviewer',
      reviewed_images: [imageDigest], findings: [], signal_assessments: [], decision: 'PASS',
    };
    const paths = {
      plan: relative(tmpRoot, join(evidenceRoot, 'plan.json')),
      evidence: relative(tmpRoot, join(evidenceRoot, 'evidence.json')),
      review: relative(tmpRoot, join(evidenceRoot, 'review.json')),
    };
    const writeDocuments = (candidatePlan, candidateEvidence, candidateReview, { missingImage = false, missingReview = false, invalidReview = false, baselineImage = null } = {}) => {
      writeFileSync(join(evidenceRoot, 'plan.json'), JSON.stringify(candidatePlan));
      writeFileSync(join(evidenceRoot, 'evidence.json'), JSON.stringify(candidateEvidence));
      if (missingReview) rmSync(join(evidenceRoot, 'review.json'), { force: true });
      else if (invalidReview) writeFileSync(join(evidenceRoot, 'review.json'), '{"kind":');
      else writeFileSync(join(evidenceRoot, 'review.json'), JSON.stringify(candidateReview));
      if (missingImage) rmSync(join(evidenceRoot, 'target.png'), { force: true });
      else writeFileSync(join(evidenceRoot, 'target.png'), image);
      if (candidatePlan.baseline) writeFileSync(join(evidenceRoot, candidatePlan.baseline.path), baselineImage || image);
    };
    const expectStatus = (label, candidateEvidence, candidateReview, expected, options = {}, candidatePlan = plan) => {
      writeDocuments(candidatePlan, candidateEvidence, candidateReview, options);
      const outcome = validateUiEvidenceFiles(tmpRoot, paths.plan, paths.evidence, paths.review);
      if (outcome.status !== expected) errors.push(`ui-evidence fixture ${label}: expected ${expected}, got ${JSON.stringify(outcome)}`);
      return outcome;
    };

    expectStatus('valid PASS', evidence, review, 'PASS');
    const lifecyclePass = evaluateMainStopGate(
      tmpRoot,
      's-ui-valid-pass',
      {
        lastAssistantText: [
          'UI_GATE: PASS',
          `UI_PLAN: ${paths.plan}`,
          `UI_EVIDENCE: ${paths.evidence}`,
          `UI_REVIEW: ${paths.review}`,
        ].join('\n'),
      },
      { stateFile: join(tmpRoot, 'lifecycle-state.json'), sandbox: true }
    );
    if (lifecyclePass.decision !== 'allow') {
      errors.push(`stop-gate: valid UI_GATE PASS should allow stop, got ${JSON.stringify(lifecyclePass)}`);
    }
    expectStatus('missing image', evidence, review, 'NOT_RUN', { missingImage: true });
    const loginEvidence = { ...evidence, captures: [{ ...evidence.captures[0], actual_url: 'https://auth.cogain.com.vn/login' }] };
    expectStatus('login redirect', loginEvidence, { ...review, evidence_digest: digestUiEvidence(loginEvidence) }, 'BLOCKED');
    const emptyMatrix = { ...evidence, captures: [] };
    expectStatus('empty capture matrix', emptyMatrix, { ...review, evidence_digest: digestUiEvidence(emptyMatrix) }, 'FAIL');
    const emptyRoutes = { ...plan, routes: [] };
    expectStatus('empty route plan', evidence, review, 'FAIL', {}, emptyRoutes);
    const emptyViewports = { ...plan, viewports: [] };
    expectStatus('empty viewport plan', evidence, review, 'FAIL', {}, emptyViewports);
    const emptyStatePlan = { ...plan, routes: [{ ...plan.routes[0], state: '' }] };
    const emptyStateEvidence = { ...evidence, captures: [{ ...evidence.captures[0], state: '' }] };
    expectStatus('empty route state', emptyStateEvidence, { ...review, evidence_digest: digestUiEvidence(emptyStateEvidence) }, 'FAIL', {}, emptyStatePlan);
    const originalSource = readFileSync(sourceFile, 'utf8');
    writeFileSync(sourceFile, `${originalSource}export const changed = true;\n`);
    expectStatus('source changed after capture', evidence, review, 'BLOCKED');
    writeFileSync(sourceFile, originalSource);
    const baselinePlan = { ...plan, baseline: { path: 'baseline.png', sha256: digestUiEvidence(image) } };
    const baselineEvidence = {
      ...evidence, plan_digest: digestUiEvidence(baselinePlan),
      captures: [{ ...evidence.captures[0], baseline: baselinePlan.baseline }],
    };
    const baselineReview = {
      ...review, plan_digest: baselineEvidence.plan_digest, evidence_digest: digestUiEvidence(baselineEvidence),
    };
    expectStatus('unchanged exemplar image', baselineEvidence, baselineReview, 'PASS', {}, baselinePlan);
    expectStatus('changed exemplar image', baselineEvidence, baselineReview, 'BLOCKED', { baselineImage: createPng(320, 240, 57) }, baselinePlan);
    const signalEvidence = {
      ...evidence,
      captures: [{
        ...evidence.captures[0],
        review_signals: [{ code: 'suspected_layout_issue', message: 'Needs independent visual review', category: 'broken', assessment: 'needs_follow_up' }],
      }],
    };
    expectStatus('review category override', signalEvidence, {
      ...review, evidence_digest: digestUiEvidence(signalEvidence),
      signal_assessments: [{ code: 'suspected_layout_issue', message: 'Reviewer classified as visual preference', category: 'taste', assessment: 'dismissed' }],
    }, 'PASS');
    expectStatus('review error', evidence, { ...review, decision: 'FAIL' }, 'FAIL');
    const missingReview = expectStatus('missing review', evidence, review, 'NOT_RUN', { missingReview: true });
    if (missingReview.status === 'PASS') errors.push('ui-evidence fixture missing review: validator must not report PASS');
    const invalidReview = expectStatus('invalid review JSON', evidence, review, 'FAIL', { invalidReview: true });
    if (invalidReview.status === 'PASS') errors.push('ui-evidence fixture invalid review: validator must not report PASS');
    for (const label of ['missing-review', 'invalid-review']) {
      writeDocuments(plan, evidence, review, { [label === 'missing-review' ? 'missingReview' : 'invalidReview']: true });
      const result = evaluateMainStopGate(tmpRoot, `s-ui-${label}`, {
        lastAssistantText: ['UI_GATE: PASS', `UI_PLAN: ${paths.plan}`, `UI_EVIDENCE: ${paths.evidence}`, `UI_REVIEW: ${paths.review}`].join('\n'),
      }, { stateFile: join(tmpRoot, `state-${label}.json`), sandbox: true });
      if (result.decision !== 'block') errors.push(`stop-gate: ${label} must block UI_GATE PASS, got ${JSON.stringify(result)}`);
    }
    const unresolvedEvidence = {
      ...evidence,
      captures: [{
        ...evidence.captures[0],
        review_signals: [{ code: 'unresolved_review', message: 'Reviewer assessment is pending', category: 'broken', assessment: 'needs_follow_up' }],
      }],
    };
    expectStatus('unresolved review signal', unresolvedEvidence, {
      ...review, evidence_digest: digestUiEvidence(unresolvedEvidence),
      signal_assessments: [{ code: 'unresolved_review', message: 'Reviewer assessment is pending', category: 'broken', assessment: 'needs_follow_up' }],
    }, 'BLOCKED');
    for (const [index, example] of [
      '```text\nUI_GATE: PASS\n```',
      '   ```long-fence\nUI_GATE: PASS\n   ```',
      '~~~~\nUI_GATE: PASS\n~~~~',
      '````js\nUI_GATE: PASS\n```',
      '~~~text\nUI_GATE: PASS',
    ].entries()) {
      const result = evaluateMainStopGate(tmpRoot, `s-ui-fence-${index}`, { lastAssistantText: example }, {
        stateFile: join(tmpRoot, `state-fence-${index}.json`), sandbox: true,
      });
      if (result.decision !== 'allow') errors.push(`stop-gate: fenced UI example ${index} must not be a PASS claim`);
    }

    function createPng(width, height, value) {
      const crcTable = Array.from({ length: 256 }, (_, initial) => {
        let crc = initial;
        for (let bit = 0; bit < 8; bit++) crc = (crc & 1) ? 0xedb88320 ^ (crc >>> 1) : crc >>> 1;
        return crc >>> 0;
      });
      const crc32 = (buffer) => {
        let crc = 0xffffffff;
        for (const byte of buffer) crc = crcTable[(crc ^ byte) & 0xff] ^ (crc >>> 8);
        return (crc ^ 0xffffffff) >>> 0;
      };
      const chunk = (type, data) => {
        const name = Buffer.from(type);
        const length = Buffer.alloc(4);
        length.writeUInt32BE(data.length);
        const checksum = Buffer.alloc(4);
        checksum.writeUInt32BE(crc32(Buffer.concat([name, data])));
        return Buffer.concat([length, name, data, checksum]);
      };
      const header = Buffer.alloc(13);
      header.writeUInt32BE(width, 0);
      header.writeUInt32BE(height, 4);
      header.set([8, 6, 0, 0, 0], 8);
      const rowLength = width * 4 + 1;
      const pixels = Buffer.alloc(rowLength * height);
      for (let y = 0; y < height; y++) {
        const row = y * rowLength;
        for (let x = 0; x < width; x++) {
          const pixel = row + 1 + x * 4;
          pixels[pixel] = value;
          pixels[pixel + 1] = value ^ 0x5a;
          pixels[pixel + 2] = value ^ 0xa5;
          pixels[pixel + 3] = 255;
        }
      }
      return Buffer.concat([
        Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
        chunk('IHDR', header),
        chunk('IDAT', deflateSync(pixels)),
        chunk('IEND', Buffer.alloc(0)),
      ]);
    }
  } catch (error) {
    errors.push(`ui-evidence fixtures could not exercise the validator: ${error.message}`);
  } finally {
    rmSync(tmpRoot, { recursive: true, force: true });
  }
}

function validateUiUxMcpEngine() {
  const planPath = join(repoRoot, '.agent', 'workflows', 'plan.md');
  if (existsSync(planPath)) {
    const planBytes = statSync(planPath).size;
    if (planBytes > 24576) {
      errors.push(`.agent/workflows/plan.md (${planBytes} bytes) vượt trần 24576 bytes; giữ gọn để đọc trọn vẹn không bị cắt.`);
    }
  }

  const tmpRoot = mkdtempSync(join(tmpdir(), 'cogain-uiux-'));
  try {
    const emptyRes = inspectAppPalette({ root: tmpRoot });
    if (emptyRes.status !== 'not_applicable') {
      errors.push(`ui-ux fixture empty repo: expected status not_applicable, got ${emptyRes.status}`);
    }
    const emptyCat = catalogUiPrimitives({ root: tmpRoot });
    if (emptyCat.status !== 'not_applicable') {
      errors.push(`ui-ux fixture empty catalog: expected not_applicable, got ${emptyCat.status}`);
    }

    const appCssDir = join(tmpRoot, 'frontend', 'sampleapp', 'src');
    const sharedDir = join(tmpRoot, 'frontend', 'shared', 'ui');
    mkdirSync(appCssDir, { recursive: true });
    mkdirSync(sharedDir, { recursive: true });
    writeFileSync(
      join(appCssDir, 'index.css'),
      '@import "tailwindcss";\n@theme inline { --color-primary: var(--primary); }\n:root { --primary: var(--figma-brand-500, #008c7d); }\n.dark { --primary: oklch(0.922 0 0); }\n'
    );

    const pal = inspectAppPalette({ app: 'sampleapp', root: tmpRoot });
    if (pal.status !== 'confirmed' || !pal.apps?.[0]?.anomalies?.some((a) => a.kind === 'dark_mode_primary_drift')) {
      errors.push(`ui-ux fixture palette: expected dark_mode_primary_drift anomaly, got ${JSON.stringify(pal)}`);
    }
    if ((pal.apps?.[0]?.themeMappingTokens ?? 0) < 1 || pal.apps?.[0]?.tokens?.['--border']?.light !== null) {
      errors.push(`ui-ux fixture palette: expected @theme parsed and missing --border null, got ${JSON.stringify(pal.apps?.[0])}`);
    }

    const budgetList = calculateViewportBudget(
      {
        layout: 'list',
        viewportWidth: 1440,
        viewportHeight: 900,
        columns: [{ id: 'code', minWidth: 140 }, { id: 'name', minWidth: 240 }],
        rowActions: [{ key: 'view' }, { key: 'edit' }, { key: 'delete' }],
      },
      tmpRoot
    );
    if (budgetList.metrics?.pageContentWidth !== 1078 || budgetList.verdict !== 'fits') {
      errors.push(`ui-ux fixture budget list: expected width=1078 verdict=fits, got ${JSON.stringify(budgetList)}`);
    }

    const budgetDetail = calculateViewportBudget({ layout: 'detail-with-timeline', viewportWidth: 1440, viewportHeight: 900 }, tmpRoot);
    if (!budgetDetail.metrics || budgetDetail.metrics.mainWidth >= budgetList.metrics.pageContentWidth) {
      errors.push(`ui-ux fixture budget detail-with-timeline should shrink mainWidth below list (${JSON.stringify(budgetDetail)})`);
    }

    const budgetBadAction = calculateViewportBudget(
      { layout: 'list', rowActions: [{ key: 'custom', hasCustomElement: true }] },
      tmpRoot
    );
    if (budgetBadAction.verdict !== 'invalid_action_config') {
      errors.push(`ui-ux fixture budget bad custom action: expected invalid_action_config, got ${budgetBadAction.verdict}`);
    }

    const badTsxPath = join(tmpRoot, 'frontend', 'sampleapp', 'src', 'bad.tsx');
    const badCode = [
      "import { ResizableWrapTable } from '@shared/components/resizable-wrap-table';",
      "import { CustomTable } from '@shared/components/custom-table';",
      "import { Button } from '@shared/ui/button';",
      "export function Demo({ q }: { q: { isFetching: boolean } }) {",
      "  const items = new Set<string>(['a']);",
      "  const InlineRow = () => <div>{items.size}</div>;",
      "  return (",
      "    <div>",
      "      <InlineRow />",
      "      <Button>Luu</Button>",
      "      <CustomTable data={[]} columns={[]} loading={q.isFetching} />",
      "      <ResizableWrapTable data={[]} columns={[]} footer={<div>Tong</div>} />",
      "    </div>",
      "  );",
      "}",
    ].join('\n');
    writeFileSync(badTsxPath, badCode);

    const pdfTsxPath = join(tmpRoot, 'frontend', 'sampleapp', 'src', 'doc-pdf.tsx');
    writeFileSync(
      pdfTsxPath,
      "import { Document, Text } from '@react-pdf/renderer';\nexport const Doc = () => <Document><Text style={{ color: '#1f2937' }}>Hi</Text></Document>;\n"
    );

    const brokenTsxPath = join(tmpRoot, 'frontend', 'sampleapp', 'src', 'incomplete.tsx');
    writeFileSync(brokenTsxPath, 'export function Half() { return <div><span>; }\n');

    // Run audit against repoRoot when typescript exists (so AST path is verified); fallback checks degraded status cleanly.
    const auditBad = auditTsxUx({ paths: [badTsxPath], root: isStandaloneKit ? tmpRoot : repoRoot });
    if (auditBad.parser_mode === 'degraded-regex') {
      if (auditBad.status !== 'degraded' || !Array.isArray(auditBad.skipped_rules) || auditBad.skipped_rules.length === 0) {
        errors.push(`ui-ux degraded fixture: expected degraded status + skipped_rules, got ${JSON.stringify(auditBad)}`);
      }
    } else if (auditBad.parser_mode === 'typescript-ast') {
      const ruleIds = new Set(auditBad.findings.map((f) => f.rule_id));
      for (const expectedRule of ['resizable-table-footer-outside-table', 'table-loading-uses-isfetching', 'inline-component-in-render']) {
        if (!ruleIds.has(expectedRule)) {
          errors.push(`ui-ux AST fixture missed ${expectedRule}: got ${[...ruleIds].join(', ')}`);
        }
      }
      const noisyTsxPath = join(tmpRoot, 'frontend', 'sampleapp', 'src', 'noisy-with-broken.tsx');
      const manyHexLines = Array.from({ length: 30 }, (_, i) => `      <div className="bg-red-500">r${i}</div>`).join('\n');
      writeFileSync(
        noisyTsxPath,
        `import { ResizableWrapTable } from '@shared/components/resizable-wrap-table';\nexport function Noisy() {\n  return <div>\n${manyHexLines}\n    <ResizableWrapTable data={[]} columns={[]} footer={<div>Tong</div>} />\n  </div>;\n}\n`
      );
      const prioritizedConfirmed = auditTsxUx({ paths: [noisyTsxPath], root: repoRoot, confirmedOnly: true, maxFindings: 1 });
      if (prioritizedConfirmed.findings?.[0]?.rule_id !== 'resizable-table-footer-outside-table') {
        errors.push(`ui-ux confirmedOnly prioritization failed: got ${JSON.stringify(prioritizedConfirmed.findings)}`);
      }
      if (auditBad.findings.some((f) => /whitespace-nowrap|Set/.test(f.message))) {
        errors.push('ui-ux AST fixture reported forbidden false-positive on Button whitespace-nowrap or Set');
      }
      const lineFiltered = auditTsxUx({
        paths: [badTsxPath],
        root: repoRoot,
        changedLinesByFile: { [badTsxPath]: [1, 2, 3, 10] },
      });
      if (lineFiltered.findings.length !== 0) {
        errors.push(`ui-ux changedLinesByFile filter leaked unchanged lines: ${JSON.stringify(lineFiltered.findings)}`);
      }
      const auditPdf = auditTsxUx({ paths: [pdfTsxPath], root: repoRoot });
      if (auditPdf.findings.length !== 0) {
        errors.push(`ui-ux PDF exemption failed: ${JSON.stringify(auditPdf.findings)}`);
      }
      const auditInc = auditTsxUx({ paths: [brokenTsxPath], root: repoRoot });
      if (auditInc.status !== 'incomplete' || auditInc.findings.length !== 0) {
        errors.push(`ui-ux incomplete TSX syntax should return incomplete with 0 findings, got ${JSON.stringify(auditInc)}`);
      }
      const changedMapOnlySafeEdit = buildChangedLinesMapFromChecks(tmpRoot, [
        { tool_name: 'Edit', tool_input: { file_path: badTsxPath, new_content: '<Button>Luu</Button>' }, _incremental: true },
      ]);
      const untouchedFooterFiltered = auditTsxUx({
        paths: [badTsxPath],
        root: repoRoot,
        changedLinesByFile: changedMapOnlySafeEdit,
      });
      if (untouchedFooterFiltered.findings.length !== 0) {
        errors.push(`ui-ux buildChangedLinesMapFromChecks leaked untouched footer line: ${JSON.stringify(untouchedFooterFiltered.findings)}`);
      }
    }

    const bpOk = validateUxBlueprint(
      {
        blueprint: {
          user_goal: 'Duyet du toan nhanh',
          screen_archetype: 'crud-list',
          app: 'sampleapp',
          layout: 'list',
          primary_actions: ['Tao moi'],
          states: { loading: 'skeleton', empty: 'empty', error: 'retry' },
          viewport_budget_input: { viewportWidth: 1440, columns: [{ id: 'code', width: 140 }] },
        },
      },
      tmpRoot
    );
    if (!bpOk.schema_valid || !bpOk.pre_code_blueprint) {
      errors.push(`ui-ux blueprint valid fixture failed: ${JSON.stringify(bpOk)}`);
    }
  } catch (error) {
    errors.push(`ui-ux fixtures failed: ${error.message}`);
  } finally {
    rmSync(tmpRoot, { recursive: true, force: true });
  }
}

validateUiUxMcpEngine();

const execFileAsync = promisify(execFile);

async function runPool(items, limit, worker) {
  if (items.length === 0) return;
  let cursor = 0;
  const count = Math.min(limit, items.length);
  await Promise.all(
    Array.from({ length: count }, async () => {
      while (cursor < items.length) {
        const idx = cursor++;
        await worker(items[idx], idx);
      }
    }),
  );
}

async function validateSkillHygieneSyntaxCliRegistryAndHarnessDrift() {
  for (const skillDirEntry of readdirSync(skillRoot, { withFileTypes: true })) {
    if (!skillDirEntry.isDirectory()) continue;
    const scriptsDir = join(skillRoot, skillDirEntry.name, 'scripts');
    if (existsSync(scriptsDir) && statSync(scriptsDir).isDirectory()) {
      const items = readdirSync(scriptsDir).filter((n) => n !== '.DS_Store');
      if (items.length === 0) {
        errors.push(`${relative(repoRoot, scriptsDir)}: empty scripts directory in active skill`);
      }
    }
  }

  const scanDirs = [skillRoot, join(repoRoot, '.agent', 'scripts')];
  const pathExemptFiles = new Set([
    '.agent/scripts/sys_watcher.py',
    '.agent/scripts/sync-agent-kit.mjs',
    '.agent/scripts/validate-agent-system.mjs',
  ]);
  const textExt = /\.(?:md|mjs|js|cjs|py|sh|json|ts|tsx|yml|yaml|rs|toml)$/i;
  const winRuntimePathRe = /\/mnt\/[a-zA-Z]\/Users\//;
  const syntaxChecks = [];

  function scanTree(dir) {
    if (!existsSync(dir)) return;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === 'node_modules' || entry.name === 'target') continue;
      const full = join(dir, entry.name);
      const rel = relative(repoRoot, full);
      if (entry.isDirectory()) {
        if (entry.name === '__pycache__') {
          errors.push(`${rel}: forbidden __pycache__ directory`);
          continue;
        }
        scanTree(full);
        continue;
      }
      if (/^\.temp-/.test(entry.name) || entry.name.endsWith('.pyc')) {
        errors.push(`${rel}: forbidden temp/bytecode artifact '${entry.name}'`);
        continue;
      }
      if (/\.(?:mjs|js|cjs)$/i.test(entry.name)) {
        syntaxChecks.push({ kind: 'js', full, rel });
      } else if (entry.name.endsWith('.py')) {
        syntaxChecks.push({ kind: 'py', full, rel });
      }
      if (textExt.test(entry.name) && !pathExemptFiles.has(rel)) {
        const text = readFileSync(full, 'utf8');
        if (winRuntimePathRe.test(text)) {
          errors.push(`${rel}: hardcoded /mnt/<drive>/Users/ path in runtime skill/script`);
        }
      }
    }
  }
  for (const d of scanDirs) scanTree(d);

  const cliHelpChecks = [];
  const cliRegistryPath = join(contractRoot, 'cli-registry.json');
  if (!existsSync(cliRegistryPath)) {
    errors.push('.agent/contracts/cli-registry.json: missing CLI registry');
  } else {
    const cliReg = readJson(cliRegistryPath);
    if (!cliReg || cliReg.schemaVersion !== 1 || !Array.isArray(cliReg.clis)) {
      errors.push('.agent/contracts/cli-registry.json: schemaVersion 1 and clis[] required');
    } else {
      const seenIds = new Set();
      for (const entry of cliReg.clis) {
        if (!entry?.id || !entry?.owner_skill || !entry?.entrypoint || !entry?.runtime) {
          errors.push('.agent/contracts/cli-registry.json: each CLI needs id, owner_skill, entrypoint, runtime');
          continue;
        }
        if (seenIds.has(entry.id)) errors.push(`.agent/contracts/cli-registry.json: duplicate CLI id '${entry.id}'`);
        seenIds.add(entry.id);
        if (isStandaloneKit && entry.standalone_kit === false) continue;
        if (!skills.has(entry.owner_skill)) {
          errors.push(`.agent/contracts/cli-registry.json:${entry.id}: missing owner_skill '${entry.owner_skill}'`);
        }
        const absEntry = join(repoRoot, entry.entrypoint);
        if (!existsSync(absEntry)) {
          errors.push(`.agent/contracts/cli-registry.json:${entry.id}: missing entrypoint '${entry.entrypoint}'`);
          continue;
        }
        if (entry.help_check !== false) {
          const bin =
            entry.runtime === 'python3'
              ? 'python3'
              : entry.runtime === 'bash' || entry.runtime === 'shell'
                ? 'bash'
                : process.execPath;
          const args = entry.runtime === 'python3' ? ['-B', absEntry, '--help'] : [absEntry, '--help'];
          cliHelpChecks.push({ id: entry.id, bin, args });
        }
      }
    }
  }

  await Promise.all([
    runPool(syntaxChecks, 8, async (item) => {
      try {
        if (item.kind === 'js') {
          await execFileAsync(process.execPath, ['--check', item.full], { cwd: repoRoot, timeout: 10000 });
        } else {
          await execFileAsync('python3', ['-B', '-c', "import ast,sys; ast.parse(open(sys.argv[1],'rb').read(), sys.argv[1])", item.full], { cwd: repoRoot, timeout: 10000 });
        }
      } catch (err) {
        const prefix = item.kind === 'js' ? 'node --check' : 'python3 ast.parse';
        errors.push(`${item.rel}: ${prefix} failed (${String(err.stderr || err.message).trim().split('\n')[0]})`);
      }
    }),
    runPool(cliHelpChecks, 8, async (item) => {
      try {
        await execFileAsync(item.bin, item.args, { cwd: repoRoot, timeout: 10000 });
      } catch (err) {
        errors.push(`.agent/contracts/cli-registry.json:${item.id}: --help failed (${err.code ?? err.message})`);
      }
    }),
  ]);

  if (!isStandaloneKit) {
    const extractBody = (raw) => raw.replace(/^---\s*\n[\s\S]*?\n---\s*\n/, '');
    for (const agentFile of walk(agentRoot, (p) => p.endsWith('.md'))) {
      const name = relative(agentRoot, agentFile);
      const canonicalBody = extractBody(readFileSync(agentFile, 'utf8')).trim();
      const claudeFile = join(repoRoot, '.claude', 'agents', name);
      if (!existsSync(claudeFile)) {
        warnings.push(`.claude/agents/${name}: missing generated/linked agent profile`);
      } else if (extractBody(readFileSync(claudeFile, 'utf8')).trim() !== canonicalBody) {
        warnings.push(`.claude/agents/${name}: harness agent body drift vs .agent/agents/${name}`);
      }
      for (const pair of [
        [join(repoRoot, '.agent', 'harness', 'agy', 'agents', name), join(repoRoot, '.agents', 'agents', name), `.agents/agents/${name}`],
        [join(repoRoot, '.agent', 'harness', 'omp', 'agents', name), join(repoRoot, '.omp', 'agents', name), `.omp/agents/${name}`],
      ]) {
        const [hdrFile, outFile, outLabel] = pair;
        if (!existsSync(hdrFile)) continue;
        if (!existsSync(outFile)) {
          warnings.push(`${outLabel}: missing rendered harness agent (run install-harness-wiring.sh)`);
          continue;
        }
        const expected = `${readFileSync(hdrFile, 'utf8')}\n${canonicalBody}`.trim();
        const actual = readFileSync(outFile, 'utf8').trim();
        if (actual !== expected) {
          warnings.push(`${outLabel}: harness agent body drift vs .agent/agents/${name}`);
        }
      }
    }
  }
}

async function validateCodemodFixtures() {
  const codemodBin = join(skillRoot, 'codemod', 'scripts', 'codemod.mjs');
  const fixtureDir = join(skillRoot, 'codemod', 'fixtures');
  if (!existsSync(codemodBin) || !existsSync(fixtureDir)) return;

  const cases = [
    { tx: 'query-initial-loading', file: '.agent/skills/codemod/fixtures/sample-table.fixture.tsx', minChanges: 1, minFindings: 2 },
    { tx: 'query-initial-loading', file: '.agent/skills/codemod/fixtures/ambiguous-table.fixture.tsx', exactChanges: 0, minSkipped: 4 },
    { tx: 'zod-guid', file: '.agent/skills/codemod/fixtures/zod-and-route.fixture.ts', exactChanges: 1, minFindings: 2, minSkipped: 2 },
    { tx: 'route-search-optional', file: '.agent/skills/codemod/fixtures/zod-and-route.fixture.ts', exactChanges: 1, minFindings: 1, minSkipped: 2 },
    { tx: 'lucide-named-import', file: '.agent/skills/codemod/fixtures/lucide-ns.fixture.tsx', exactChanges: 1, minFindings: 1 },
    { tx: 'lucide-named-import', file: '.agent/skills/codemod/fixtures/lucide-ns-collision.fixture.tsx', exactChanges: 0, minSkipped: 1 },
    { tx: 'apply-sortkey-mapping', file: '.agent/skills/codemod/fixtures/sortkey-columns.fixture.ts', exactChanges: 1, minFindings: 1, minSkipped: 1 },
  ];

  await runPool(cases, 6, async (c) => {
    if (!existsSync(join(repoRoot, c.file))) {
      errors.push(`.agent/skills/codemod: missing fixture '${c.file}'`);
      return;
    }
    try {
      const { stdout: out } = await execFileAsync(process.execPath, [codemodBin, 'preview', '--transform', c.tx, '--paths', c.file, '--json'], {
        cwd: repoRoot,
        encoding: 'utf8',
        timeout: 15000,
      });
      const res = JSON.parse(out);
      if (c.exactChanges !== undefined && res.changes.length !== c.exactChanges) {
        errors.push(`codemod fixture ${c.tx}:${c.file}: expected ${c.exactChanges} changes, got ${res.changes.length}`);
      }
      if (c.minChanges !== undefined && res.changes.length < c.minChanges) {
        errors.push(`codemod fixture ${c.tx}:${c.file}: expected >=${c.minChanges} changes, got ${res.changes.length}`);
      }
      if (c.minFindings !== undefined && res.findings.length < c.minFindings) {
        errors.push(`codemod fixture ${c.tx}:${c.file}: expected >=${c.minFindings} findings, got ${res.findings.length}`);
      }
      if (c.minSkipped !== undefined && res.skipped.length < c.minSkipped) {
        errors.push(`codemod fixture ${c.tx}:${c.file}: expected >=${c.minSkipped} skipped, got ${res.skipped.length}`);
      }
    } catch (err) {
      if (isStandaloneKit && err.code === 3) return;
      errors.push(`codemod fixture ${c.tx}:${c.file}: preview failed (${err.code ?? err.message})`);
    }
  });
}

async function validateCliSecurityGates() {
  const mustBlockJobs = [];
  const queueBlock = (label, args) => mustBlockJobs.push({ label, args });

  const pgCli = join(skillRoot, 'postgresql', 'scripts', 'pg-readonly.mjs');
  if (existsSync(pgCli)) {
    queueBlock('pg-readonly mid-line backslash', [pgCli, 'query', '--env-pg', '--sql', 'SELECT 1 \\! id #', '--json']);
    queueBlock('pg-readonly dollar tag bypass', [pgCli, 'explain', '--env-pg', '--sql', 'SELECT 1 AS x$a$ ; DROP TABLE t ; SELECT 1 AS y$a$', '--json']);
    queueBlock('pg-readonly non-ASCII dollar tag', [pgCli, 'explain', '--env-pg', '--sql', "select $é$ ' $é$ ; COMMIT; DROP TABLE t", '--json']);
    queueBlock('pg-readonly CR comment bypass', [pgCli, 'explain', '--env-pg', '--sql', 'select 1 --\r; COMMIT; DROP TABLE t', '--json']);
    queueBlock('pg-readonly E-string bypass', [pgCli, 'query', '--env-pg', '--sql', "SELECT E'\\'' ) t; DROP TABLE t -- '", '--json']);
    queueBlock('pg-readonly unicode escape', [pgCli, 'query', '--env-pg', '--sql', 'SELECT U&"dbl\\0069nk_exec"()', '--json']);
    queueBlock('pg-readonly dblink_exec', [pgCli, 'query', '--env-pg', '--sql', "SELECT dblink_exec('x','select 1')", '--json']);
    queueBlock('pg-readonly SET', [pgCli, 'query', '--env-pg', '--sql', 'SET work_mem = 64', '--json']);
    queueBlock('pg-readonly set_config', [pgCli, 'query', '--env-pg', '--sql', "SELECT set_config('statement_timeout','0',false)", '--json']);
    queueBlock('pg-readonly pg_try_advisory_xact_lock', [pgCli, 'query', '--env-pg', '--sql', 'SELECT pg_try_advisory_xact_lock(1)', '--json']);
    queueBlock('pg-readonly pg_notify', [pgCli, 'query', '--env-pg', '--sql', "SELECT pg_notify('c','p')", '--json']);
    queueBlock('pg-readonly pg_stat_reset', [pgCli, 'query', '--env-pg', '--sql', 'SELECT pg_stat_reset()', '--json']);
    queueBlock('pg-readonly loread', [pgCli, 'query', '--env-pg', '--sql', 'SELECT loread(lo_open(1,0),10)', '--json']);
  }

  const dispatchCli = join(skillRoot, 'orchestrate', 'scripts', 'check-dispatch.mjs');
  if (existsSync(dispatchCli)) {
    queueBlock('check-dispatch dotted dir overlap', [
      dispatchCli, 'validate', '--role', 'backend-specialist',
      '--paths-a', 'backend/src/Services/ServiceDesk/ServiceDesk.API',
      '--paths-b', 'backend/src/Services/ServiceDesk/ServiceDesk.API/Program.cs',
      '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch bare deny dir', [
      dispatchCli, 'validate', '--role', 'backend-specialist',
      '--paths-a', 'backend/tests', '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch parent glob covering deny', [
      dispatchCli, 'validate', '--role', 'backend-specialist',
      '--paths-a', 'backend/**', '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch mid-segment deny wildcard', [
      dispatchCli, 'validate', '--role', 'backend-specialist',
      '--paths-a', 'backend/src/Services/Foo/*igrations/x.sql', '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch wildcard covering deny dir', [
      dispatchCli, 'validate', '--role', 'backend-specialist',
      '--paths-a', 'backend/*/Services/Foo/x.cs', '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch zero write_paths role', [
      dispatchCli, 'validate', '--role', 'verifier',
      '--paths-a', 'backend/a.cs', '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch glob overlap', [
      dispatchCli, 'validate', '--role', 'frontend-specialist',
      '--paths-a', 'frontend/hrm/src/**/*.tsx',
      '--paths-b', 'frontend/hrm/src/routes/a.tsx',
      '--acceptance', 'Pass', '--json',
    ]);
    queueBlock('check-dispatch path traversal', [
      dispatchCli, 'validate', '--role', 'frontend-specialist',
      '--paths-a', 'frontend/../.agent/rules/x.md',
      '--acceptance', 'Pass', '--json',
    ]);
  }

  await runPool(mustBlockJobs, 8, async ({ label, args }) => {
    try {
      await execFileAsync(process.execPath, args, { cwd: repoRoot, encoding: 'utf8', timeout: 10000 });
      errors.push(`${label}: expected policy-deny exit 2, got 0`);
    } catch (err) {
      if (err.code !== 2) {
        errors.push(`${label}: expected exit 2, got ${err.code ?? err.message}`);
      }
    }
  });
}

await Promise.all([
  validateSkillHygieneSyntaxCliRegistryAndHarnessDrift(),
  validateCodemodFixtures(),
  validateCliSecurityGates(),
]);

function writeCatalog() {
  const entries = [...skills.entries()].sort(([a], [b]) => a.localeCompare(b));
  const project = entries.filter(([name]) => name.startsWith('cogain-'));
  const generic = entries.filter(([name]) => !name.startsWith('cogain-'));
  const quarantined = governance?.quarantinedSkills ?? [];
  const row = ([name, skill]) => `- \`${name}\`: ${skill.metadata.description}`;
  const output = [
    `# Skill Catalog (${entries.length} skills)`,
    '',
    '> Generated by `node .agent/scripts/validate-agent-system.mjs --write-catalog`. Do not edit the inventory manually.',
    '',
    '## Routing Policy',
    '',
    '- Project-native skills own Cogain procedures and override generic examples when they conflict.',
    '- Load only skills that change the current decision; a local task normally needs one router plus one or two domain skills.',
    '- Source code and `AI_RULES.md` remain higher-priority truth sources.',
    '- Quarantined skills live under `.agent/quarantine/skills` and are not part of active auto-discovery.',
    '',
    `## Project-Native (${project.length})`,
    '',
    ...project.map(row),
    '',
    `## Generic / Transferable (${generic.length})`,
    '',
    ...generic.map(row),
    '',
    `## Quarantined (${quarantined.length})`,
    '',
    ...quarantined.map((skill) => `- \`${skill.name}\`: ${skill.reason} Owner after cleanup: \`${skill.ownerAfterCleanup}\`.`),
    '',
  ].join('\n');
  writeFileSync(join(repoRoot, '.agent', 'SKILLS.md'), output);
}

if (process.argv.includes('--write-catalog')) writeCatalog();

if (process.argv.includes('--show-warnings')) {
  for (const warning of warnings) console.warn(`WARN ${warning}`);
}
for (const error of errors) console.error(`ERROR ${error}`);
console.log(`Validated ${skills.size} active skills, ${quarantinedSkills.size} quarantined skills, ${walk(agentRoot, (path) => path.endsWith('.md')).length} agents, ${walk(workflowRoot, (path) => path.endsWith('.md') && !path.endsWith('/README.md')).length} workflows, and ${coveredSkills.size} eval-covered skills.`);
console.log(`${errors.length} error(s), ${warnings.length} warning(s).`);
process.exitCode = errors.length === 0 ? 0 : 1;
