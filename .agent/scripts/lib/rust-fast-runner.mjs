import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

/**
 * Resolve path to compiled `cogain-fast` binary unless Rust acceleration is disabled.
 */
export function resolveRustFastBin() {
  if (process.env.COGAIN_DISABLE_RUST === "1") {
    return null;
  }
  const explicit = process.env.COGAIN_FAST_BIN?.trim();
  const candidate = explicit
    ? resolve(explicit)
    : join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
  return existsSync(candidate) ? candidate : null;
}

/**
 * Execute `cogain-fast <subcommand> ...argv` inheriting stdio.
 * Exits the current process on execution; returns `null` when binary is missing,
 * disabled via `COGAIN_DISABLE_RUST=1`, or cannot be spawned so JS fallback can run.
 */
export function tryRunRustFast(subcommand, argv = process.argv.slice(2)) {
  const bin = resolveRustFastBin();
  if (!bin) return null;

  const res = spawnSync(bin, [subcommand, ...argv], {
    cwd: process.cwd(),
    stdio: "inherit",
    env: process.env,
  });

  if (res.error) {
    return null;
  }

  process.exit(res.status ?? 1);
}
