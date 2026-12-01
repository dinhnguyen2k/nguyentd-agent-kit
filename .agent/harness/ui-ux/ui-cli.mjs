#!/usr/bin/env node
import { readFileSync } from "node:fs";
import { tryRunRustFast } from "../../scripts/lib/rust-fast-runner.mjs";
import {
  inspectAppPalette,
  catalogUiPrimitives,
  calculateViewportBudget,
  auditTsxUx,
  validateUxBlueprint,
} from "./engine.mjs";

function parseFlags(argv) {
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
    } else {
      flags._.push(a);
    }
  }
  return flags;
}

const [sub, ...rest] = process.argv.slice(2);
if (sub === "audit" && !rest.includes("--help") && !rest.includes("-h")) {
  tryRunRustFast("ui-audit", rest);
}
const flags = parseFlags(rest);

try {
  let out;
  if (sub === "palette") {
    out = inspectAppPalette({ app: typeof flags.app === "string" ? flags.app : undefined, root: flags.root });
  } else if (sub === "primitives") {
    out = catalogUiPrimitives({ category: typeof flags.category === "string" ? flags.category : "all", root: flags.root });
  } else if (sub === "budget") {
    let payload = {};
    if (typeof flags.json === "string") payload = JSON.parse(flags.json);
    else if (typeof flags.file === "string") payload = JSON.parse(readFileSync(flags.file, "utf8"));
    else {
      payload = {
        layout: typeof flags.layout === "string" ? flags.layout : "list",
        viewportWidth: flags.width ? Number(flags.width) : 1440,
        viewportHeight: flags.height ? Number(flags.height) : 900,
        zoomPercent: flags.zoom ? Number(flags.zoom) : undefined,
        parentSidebarExpanded: Boolean(flags["parent-expanded"]),
        childSidebarOpen: flags["child-closed"] ? false : true,
        hasApprovalTree: flags["no-timeline"] ? false : true,
      };
    }
    out = calculateViewportBudget(payload, flags.root);
  } else if (sub === "audit") {
    const paths = flags._;
    out = auditTsxUx({
      paths,
      root: flags.root,
      maxFindings: flags.max ? Number(flags.max) : 25,
    });
  } else if (sub === "blueprint") {
    const bp =
      typeof flags.json === "string"
        ? JSON.parse(flags.json)
        : typeof flags.file === "string"
          ? JSON.parse(readFileSync(flags.file, "utf8"))
          : null;
    out = validateUxBlueprint({ blueprint: bp, root: flags.root });
  } else {
    console.log("Usage: cogain-ui <palette|primitives|budget|audit|blueprint> [flags|paths...]");
    process.exit(sub === "--help" || sub === "-h" ? 0 : 1);
  }
  console.log(JSON.stringify(out, null, 2));
} catch (err) {
  console.error(`cogain-ui error: ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}
