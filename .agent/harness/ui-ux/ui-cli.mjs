#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import {
  inspectAppPalette,
  catalogUiPrimitives,
  calculateViewportBudget,
  auditTsxUx,
  validateUxBlueprint,
} from "./engine.mjs";

const rustBin = process.env.COGAIN_FAST_BIN || join(homedir(), ".local", "share", "cogain-agent", "bin", "cogain-fast");
if (existsSync(rustBin)) {
  const res = spawnSync(rustBin, ["ui", ...process.argv.slice(2)], { stdio: "inherit" });
  if (res.status !== null) process.exit(res.status);
}

// Fallback khi binary Rust chưa cài trên máy mới.
const parseFlags = (argv) => {
  const flags = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a.startsWith("--")) {
      const key = a.slice(2);
      const next = argv[i + 1];
      if (!next || next.startsWith("--")) flags[key] = true;
      else {
        flags[key] = next;
        i++;
      }
    } else flags._.push(a);
  }
  return flags;
};

const [sub, ...rest] = process.argv.slice(2);
const flags = parseFlags(rest);
let out;
if (sub === "palette") out = inspectAppPalette({ app: typeof flags.app === "string" ? flags.app : undefined, root: flags.root });
else if (sub === "primitives") out = catalogUiPrimitives({ category: typeof flags.category === "string" ? flags.category : "all", root: flags.root });
else if (sub === "budget") {
  const payload = typeof flags.json === "string" ? JSON.parse(flags.json) : typeof flags.file === "string" ? JSON.parse(readFileSync(flags.file, "utf8")) : {
    layout: typeof flags.layout === "string" ? flags.layout : "list",
    viewportWidth: flags.width ? Number(flags.width) : 1440,
    viewportHeight: flags.height ? Number(flags.height) : 900,
    zoomPercent: flags.zoom ? Number(flags.zoom) : undefined,
    parentSidebarExpanded: Boolean(flags["parent-expanded"]),
    childSidebarOpen: flags["child-closed"] ? false : true,
    hasApprovalTree: flags["no-timeline"] ? false : true,
  };
  out = calculateViewportBudget(payload, flags.root);
} else if (sub === "audit") {
  out = auditTsxUx({ paths: flags._, root: flags.root, maxFindings: flags.max ? Number(flags.max) : 25 });
} else if (sub === "blueprint") {
  const bp = typeof flags.json === "string" ? JSON.parse(flags.json) : typeof flags.file === "string" ? JSON.parse(readFileSync(flags.file, "utf8")) : null;
  out = validateUxBlueprint({ blueprint: bp, root: flags.root });
} else {
  console.log("Usage: cogain-ui <palette|primitives|budget|audit|blueprint> [flags|paths...]");
  process.exit(sub === "--help" || sub === "-h" ? 0 : 1);
}
console.log(JSON.stringify(out, null, 2));
