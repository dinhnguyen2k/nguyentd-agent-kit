#!/usr/bin/env node
/**
 * Universal Playwright Executor for Claude Code
 *
 * Executes Playwright automation code from:
 * - File path: node run.js script.js
 * - Inline code: node run.js 'await page.goto("...")'
 * - Stdin: cat script.js | node run.js
 *
 * Ensures proper module resolution by running from skill directory.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

// Resolve paths relative to skill directory without mutating cwd for callers
const SKILL_DIR = __dirname;
const SKILL_NODE_MODULES = path.join(SKILL_DIR, 'node_modules');

function printHelp() {
  console.log(`Playwright Skill - Executor

Usage:
  node .agent/skills/playwright-skill/run.js <script.js>
  node .agent/skills/playwright-skill/run.js "<inline code>"
  cat script.js | node .agent/skills/playwright-skill/run.js
  node .agent/skills/playwright-skill/run.js --help

Notes:
  - Prefer 'ui-probe.cjs' + '.agent/skills/playwright-skill/lib/auth-driver.cjs' for Cogain UI probes.
  - Does not auto-run npm install or npx playwright install.`);
}

/**
 * Check if Playwright is installed
 */
function checkPlaywrightInstalled() {
  try {
    require.resolve('playwright', { paths: [SKILL_DIR] });
    return true;
  } catch (e) {
    return false;
  }
}

/**
 * Get code to execute from various sources
 */
function getCodeToExecute() {
  const args = process.argv.slice(2);

  // Case 1: File path provided
  if (args.length > 0 && fs.existsSync(args[0])) {
    const filePath = path.resolve(args[0]);
    console.log(`📄 Executing file: ${filePath}`);
    return fs.readFileSync(filePath, 'utf8');
  }

  // Case 2: Inline code provided as argument
  if (args.length > 0) {
    console.log('⚡ Executing inline code');
    return args.join(' ');
  }

  // Case 3: Code from stdin
  if (!process.stdin.isTTY) {
    console.log('📥 Reading from stdin');
    return fs.readFileSync(0, 'utf8');
  }

  // No input
  console.error('❌ No code to execute');
  printHelp();
  process.exit(1);
}

/**
 * Wrap code in async IIFE if not already wrapped, injecting absolute module paths
 * so temp files in os.tmpdir() resolve playwright and ./lib/helpers cleanly.
 */
function wrapCodeIfNeeded(code) {
  const pwEntry = require.resolve('playwright', { paths: [SKILL_DIR] });
  const helpersEntry = path.join(SKILL_DIR, 'lib', 'helpers.js');
  const hasRequire = code.includes('require(');
  const hasAsyncIIFE = code.includes('(async () => {') || code.includes('(async()=>{');

  const rewritten = code
    .replace(/require\(\s*['"]playwright['"]\s*\)/g, `require(${JSON.stringify(pwEntry)})`)
    .replace(/require\(\s*['"]\.\/lib\/helpers(?:\.js)?['"]\s*\)/g, `require(${JSON.stringify(helpersEntry)})`);

  // If it's already a complete script, return rewritten
  if (hasRequire && hasAsyncIIFE) {
    return rewritten;
  }

  // If it's just Playwright commands, wrap in full template
  if (!hasRequire) {
    return `
const { chromium, firefox, webkit, devices } = require(${JSON.stringify(pwEntry)});
const helpers = require(${JSON.stringify(helpersEntry)});

const __extraHeaders = helpers.getExtraHeadersFromEnv();

function getContextOptionsWithHeaders(options = {}) {
  if (!__extraHeaders) return options;
  return {
    ...options,
    extraHTTPHeaders: {
      ...__extraHeaders,
      ...(options.extraHTTPHeaders || {})
    }
  };
}

(async () => {
  try {
    ${rewritten}
  } catch (error) {
    console.error('❌ Automation error:', error.message);
    if (error.stack) {
      console.error(error.stack);
    }
    process.exit(1);
  }
})();
`;
  }

  // If has require but no async wrapper
  if (!hasAsyncIIFE) {
    return `
(async () => {
  try {
    ${rewritten}
  } catch (error) {
    console.error('❌ Automation error:', error.message);
    if (error.stack) {
      console.error(error.stack);
    }
    process.exit(1);
  }
})();
`;
  }

  return rewritten;
}

/**
 * Main execution
 */
async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--help') || args.includes('-h')) {
    printHelp();
    process.exit(0);
  }

  console.log('🎭 Playwright Skill - Universal Executor\n');

  // Check Playwright installation (never auto-install)
  if (!checkPlaywrightInstalled()) {
    console.error('❌ Playwright not found in skill node_modules.');
    console.error(`Please install manually when authorized: cd ${SKILL_DIR} && npm install && npx playwright install chromium`);
    process.exit(3);
  }

  const rawCode = getCodeToExecute();
  const code = wrapCodeIfNeeded(rawCode);

  const tempFile = path.join(os.tmpdir(), `cogain-pw-${process.pid}-${Date.now()}.js`);
  try {
    fs.writeFileSync(tempFile, code, { encoding: 'utf8', mode: 0o600 });
    console.log('🚀 Starting automation...\n');
    const existingNodePath = process.env.NODE_PATH ? `${SKILL_NODE_MODULES}${path.delimiter}${process.env.NODE_PATH}` : SKILL_NODE_MODULES;
    const res = spawnSync(process.execPath, [tempFile], {
      stdio: 'inherit',
      env: { ...process.env, NODE_PATH: existingNodePath },
    });
    if (res.error) throw res.error;
    process.exitCode = typeof res.status === 'number' ? res.status : 1;
  } finally {
    try {
      if (fs.existsSync(tempFile)) fs.unlinkSync(tempFile);
    } catch {
      /* ignore cleanup error */
    }
  }
}

// Run main function
main().catch(error => {
  console.error('❌ Fatal error:', error.message);
  process.exit(1);
});
