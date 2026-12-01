#!/usr/bin/env node
/**
 * Forwarder mỏng cho lệnh `code-inventory.mjs` -> Rust `cogain-fast inventory`.
 * Giữ lại entrypoint để không làm đứt các quy trình và cổng R4 đang gọi `node .agent/scripts/code-inventory.mjs`.
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const rustBin = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
const res = existsSync(rustBin)
  ? spawnSync(rustBin, ["inventory", ...process.argv.slice(2)], { stdio: "inherit", env: process.env })
  : spawnSync("bash", [join(HERE, "cogain-fast.sh"), "inventory", ...process.argv.slice(2)], {
      stdio: "inherit",
      env: process.env,
    });
process.exit(res.status ?? 1);
