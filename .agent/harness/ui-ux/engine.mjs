#!/usr/bin/env node
/**
 * Cogain UI-UX Core Engine (ESM thuần, 0 dependency cứng).
 * - Một lõi duy nhất dùng chung cho MCP server, `cogain-ui` CLI và hook hậu kiểm.
 * - Lazy-load `typescript` theo file đích khi có; nếu thiếu trả `degraded` tường minh (không giả PASS).
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const HARD_TAILWIND_COLOR_RE =
  /\b(?:bg|text|border|ring|from|via|to|fill|stroke)-(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-\d{2,3}(?:\/\d{1,3})?\b/g;
const LITERAL_COLOR_RE = /(#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\([^)]+\))/g;
const ALL_RAW_COLOR_RULES = [
  "resizable-table-footer-outside-table",
  "table-loading-uses-isfetching",
  "inline-component-in-render",
  "palette-hardcoded-color",
];

let cachedTs = null;
let tsLoadAttempted = false;

function findRepoRoot(startDir = process.cwd()) {
  let dir = resolve(startDir);
  for (;;) {
    if (existsSync(join(dir, ".agent", "contracts", "agent-registry.json"))) return dir;
    const parent = dirname(dir);
    if (parent === dir) return resolve(startDir);
    dir = parent;
  }
}

function loadTypeScript(root, samplePaths = []) {
  if (cachedTs) return cachedTs;
  const searchAnchors = [
    ...samplePaths.map((p) => (isAbsolute(p) ? p : join(root, p))),
    join(root, "frontend", "shared", "package.json"),
    join(root, "frontend", "bizdoc", "package.json"),
    join(root, "frontend", "erp", "package.json"),
    join(root, "package.json"),
  ];
  for (const anchor of searchAnchors) {
    try {
      const target = existsSync(anchor) ? anchor : dirname(anchor);
      if (!existsSync(target)) continue;
      const req = createRequire(existsSync(anchor) && statSync(anchor).isFile() ? anchor : join(target, "package.json"));
      const tsPath = req.resolve("typescript");
      cachedTs = req(tsPath);
      tsLoadAttempted = true;
      return cachedTs;
    } catch {
      /* thử anchor tiếp theo */
    }
  }
  if (!tsLoadAttempted && existsSync(join(root, "frontend"))) {
    try {
      for (const entry of readdirSync(join(root, "frontend"), { withFileTypes: true })) {
        if (!entry.isDirectory()) continue;
        const pkg = join(root, "frontend", entry.name, "package.json");
        if (!existsSync(pkg)) continue;
        try {
          const req = createRequire(pkg);
          const tsPath = req.resolve("typescript");
          cachedTs = req(tsPath);
          tsLoadAttempted = true;
          return cachedTs;
        } catch {
          /* skip app */
        }
      }
    } catch {
      /* ignore */
    }
  }
  tsLoadAttempted = true;
  return null;
}

function listFrontendApps(root) {
  const feDir = join(root, "frontend");
  if (!existsSync(feDir)) return [];
  const apps = [];
  for (const entry of readdirSync(feDir, { withFileTypes: true })) {
    if (!entry.isDirectory() || entry.name === "shared" || entry.name.startsWith(".")) continue;
    const cssPath = join(feDir, entry.name, "src", "index.css");
    if (existsSync(cssPath)) apps.push({ app: entry.name, cssPath });
  }
  return apps.sort((a, b) => a.app.localeCompare(b.app));
}

function parseCssScopes(cssText) {
  const withoutComments = cssText.replace(/\/\*[\s\S]*?\*\//g, "");
  const imports = [];
  for (const m of withoutComments.matchAll(/@import\s+["']([^"']+)["']\s*;/g)) {
    imports.push(m[1]);
  }
  // Xóa chỉ thị @import/@charset/@layer đơn dòng trước khi tách block {} để không dính vào selector kế tiếp.
  const cleaned = withoutComments.replace(/@(?:import|charset)\s+[^;\n]+;/gi, "");
  const scopes = [];
  let idx = 0;
  const len = cleaned.length;
  while (idx < len) {
    const braceOpen = cleaned.indexOf("{", idx);
    if (braceOpen === -1) break;
    const rawHeader = cleaned.slice(idx, braceOpen);
    // Loại bỏ tuyên bố statement ngoài block (vd @custom-variant ...;) nếu có.
    const lastSemi = rawHeader.lastIndexOf(";");
    const selector = (lastSemi >= 0 ? rawHeader.slice(lastSemi + 1) : rawHeader).trim().replace(/\s+/g, " ");
    let depth = 1;
    let cur = braceOpen + 1;
    while (cur < len && depth > 0) {
      if (cleaned[cur] === "{") depth++;
      else if (cleaned[cur] === "}") depth--;
      cur++;
    }
    const body = cleaned.slice(braceOpen + 1, cur - 1);
    const vars = {};
    for (const vm of body.matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;{}]+);/g)) {
      const name = vm[1].trim();
      const val = vm[2].trim().replace(/\s+/g, " ");
      if (!vars[name]) vars[name] = [];
      vars[name].push(val);
    }
    if (Object.keys(vars).length > 0 && (/^:root\b/.test(selector) || /^\.dark\b/.test(selector) || /^@theme\b/.test(selector))) {
      const lineOffset = cleaned.slice(0, braceOpen).split(/\r?\n/).length;
      scopes.push({ selector, line: lineOffset, vars });
    }
    idx = cur;
  }
  return { imports, scopes };
}

function resolveCssVar(token, scopeVars, fallbackMap, visited = new Set()) {
  if (visited.has(token)) return { resolved: null, unresolved: true };
  visited.add(token);
  const rawList = scopeVars[token] ?? fallbackMap[token];
  if (!rawList || rawList.length === 0) return { resolved: null, unresolved: true };
  const raw = rawList[rawList.length - 1];
  const m = raw.match(/^var\(\s*(--[A-Za-z0-9_-]+)(?:\s*,\s*([^)]+))?\s*\)$/);
  if (!m) return { resolved: raw, unresolved: false };
  const inner = resolveCssVar(m[1], scopeVars, fallbackMap, visited);
  if (!inner.unresolved && inner.resolved) return inner;
  if (m[2]) return { resolved: m[2].trim(), unresolved: false };
  return { resolved: raw, unresolved: true };
}

export function inspectAppPalette({ app, root: inputRoot } = {}) {
  const root = inputRoot ? resolve(inputRoot) : findRepoRoot();
  const apps = listFrontendApps(root);
  if (apps.length === 0) {
    return {
      status: "not_applicable",
      reason: "Không tìm thấy frontend/*/src/index.css trong workspace hiện tại (standalone kit hoặc ngoài repo FE).",
      apps: [],
    };
  }
  const targets = app ? apps.filter((a) => a.app === app) : apps;
  if (app && targets.length === 0) {
    return {
      status: "confirmed",
      error: `Không tìm thấy app '${app}'. Các app hiện có: ${apps.map((a) => a.app).join(", ")}.`,
      availableApps: apps.map((a) => a.app),
    };
  }

  const results = [];
  for (const item of targets) {
    const cssText = readFileSync(item.cssPath, "utf8");
    const parsed = parseCssScopes(cssText);
    const importedLightVars = {};
    const importedDarkVars = {};
    const importedFiles = [];
    for (const imp of parsed.imports) {
      if (!imp.startsWith(".")) continue;
      const impPath = resolve(dirname(item.cssPath), imp);
      if (existsSync(impPath)) {
        importedFiles.push(relative(root, impPath));
        const impParsed = parseCssScopes(readFileSync(impPath, "utf8"));
        for (const sc of impParsed.scopes) {
          const targetMap = /^\.dark\b/.test(sc.selector) ? importedDarkVars : importedLightVars;
          for (const [k, v] of Object.entries(sc.vars)) targetMap[k] = v;
        }
      }
    }

    const rootScope = parsed.scopes.find((s) => /^:root\b/.test(s.selector));
    const darkScope = parsed.scopes.find((s) => /^\.dark\b/.test(s.selector));
    const themeScope = parsed.scopes.find((s) => /^@theme\b/.test(s.selector));
    const rootVars = rootScope?.vars || {};
    const darkVars = darkScope?.vars || {};
    const anomalies = [];

    for (const [scopeName, sc] of [
      [":root", rootScope],
      [".dark", darkScope],
    ]) {
      if (!sc) continue;
      for (const [k, list] of Object.entries(sc.vars)) {
        if (list.length > 1) {
          anomalies.push({
            severity: "warning",
            kind: "duplicate_declaration_in_scope",
            token: k,
            scope: scopeName,
            message: `${k} khai báo ${list.length} lần trong cùng scope ${scopeName}: ${list.join(" -> ")}`,
          });
        }
      }
    }

    const rawRootPrimary = rootVars["--primary"]?.[rootVars["--primary"].length - 1] || null;
    const rawDarkPrimary = darkVars["--primary"]?.[darkVars["--primary"].length - 1] || null;

    if (rawRootPrimary && rawRootPrimary.includes("--figma-") && rawDarkPrimary && !rawDarkPrimary.includes("--figma-") && /^oklch\(0\.9\d+\s+0\s+0\)/.test(rawDarkPrimary)) {
      anomalies.push({
        severity: "warning",
        kind: "dark_mode_primary_drift",
        token: "--primary",
        scope: ".dark",
        file: relative(root, item.cssPath),
        message: `.dark dùng --primary trung tính mặc định (${rawDarkPrimary}) trong khi :root dùng brand token (${rawRootPrimary}).`,
      });
    }

    const keyTokens = {};
    const mergedDarkFallback = { ...importedLightVars, ...importedDarkVars };
    for (const tok of ["--primary", "--primary-hover", "--primary-foreground", "--destructive", "--background", "--foreground", "--border", "--muted-foreground"]) {
      keyTokens[tok] = {
        light: resolveCssVar(tok, rootVars, importedLightVars).resolved,
        dark: resolveCssVar(tok, darkVars, mergedDarkFallback).resolved,
        rawLight: rootVars[tok]?.[rootVars[tok].length - 1] ?? null,
        rawDark: darkVars[tok]?.[darkVars[tok].length - 1] ?? null,
      };
    }

    results.push({
      app: item.app,
      file: relative(root, item.cssPath),
      importedThemeFiles: importedFiles,
      themeMappingTokens: Object.keys(themeScope?.vars || {}).length,
      tokens: keyTokens,
      anomalies,
      policyReminder:
        "Khóa token semantic (--primary, --background, --foreground, --destructive, --border, --muted-foreground) theo app đích; cấm mã hex hoặc bg-/text- Tailwind thô trong TSX.",
    });
  }

  return {
    status: "confirmed",
    apps: results,
  };
}

export function catalogUiPrimitives({ category = "all", root: inputRoot } = {}) {
  const root = inputRoot ? resolve(inputRoot) : findRepoRoot();
  const sharedDir = join(root, "frontend", "shared");
  if (!existsSync(sharedDir)) {
    return {
      status: "not_applicable",
      reason: "Không tìm thấy frontend/shared trong workspace hiện tại.",
      primitives: [],
    };
  }

  const candidates = [
    {
      name: "CustomTable",
      category: "table",
      path: "frontend/shared/components/custom-table.tsx",
      importPath: "@shared/components/custom-table",
      keyProps: ["columns", "data", "loading", "fetching", "rowActions", "toolbarProps", "enableFooter", "totalCount", "onPaginationChange"],
      pitfalls: [
        "Dùng `loading={query.isLoading} fetching={query.isFetching}` để không xóa trắng dữ liệu bảng thành skeleton khi refetch (`custom-table.tsx:1697,1703`).",
        "Đặt prop `footer` trên ColumnDef kèm `enableFooter={true}` cho bảng tổng hợp.",
      ],
    },
    {
      name: "ResizableWrapTable",
      category: "table",
      path: "frontend/shared/components/resizable-wrap-table.tsx",
      importPath: "@shared/components/resizable-wrap-table",
      keyProps: ["columns", "data", "rowActions", "editRowActions", "toolbarProps", "enableFooter"],
      pitfalls: [
        "KNOWN DEFECT (`resizable-wrap-table.tsx:1547-1558`): prop `footer=` hiện render `<TableFooter>` (`<tfoot>`) NGOÀI `</Table>`. Tránh thêm mới `footer=` ở màn mới; ưu tiên `CustomTable` `enableFooter` hoặc thanh tóm tắt riêng ngoài bảng.",
        "Mỗi nút `ActionItem` dùng `element` tùy biến bắt buộc khai báo `width` hữu hạn dương (`action-stack.tsx:73-78`).",
      ],
    },
    {
      name: "ActionStack & RowActions",
      category: "actions",
      path: "frontend/shared/components/custom/action-stack.tsx",
      importPath: "@shared/components/custom/action-stack",
      keyProps: ["actions", "mode='row'", "maxVisible", "columnWidth"],
      pitfalls: [
        "Công thức rộng cột thao tác: `16 + sum(action.width ?? 32) + (overflow ? 32 : 0) + max(0, count - 1) * 4`, tối thiểu 72px; tự co slot còn 2 (<768px) và 1 (<480px) (`table-row-actions.tsx:9-21`).",
        "KNOWN LEGACY CAVEAT (`action-stack.tsx:244-259`): nút icon mặc định còn class Tailwind thô (`text-blue-600`, `text-amber-600`) — không sao chép mẫu màu thô này ở code mới.",
      ],
    },
    {
      name: "TableToolbar",
      category: "table",
      path: "frontend/shared/components/custom/table-toolbar.tsx",
      importPath: "@shared/components/custom/table-toolbar",
      keyProps: ["search", "filters", "subRow", "subRowActions", "summaryRow", "resourceCode", "extraRight"],
      pitfalls: [
        "Khi dùng `subRow` (tabs), bắt buộc bọc `<TableToolbar>` bên trong Radix `<Tabs>` (`table-toolbar.tsx:71`).",
        "Không gộp filter với nút mở hộp thoại tạo mới; dùng nút hành động chính tách biệt.",
      ],
    },
    {
      name: "WorkItemDetailLayout",
      category: "layout",
      path: "frontend/shared/components/work-item-detail-layout.tsx",
      importPath: "@shared/components/work-item-detail-layout",
      keyProps: ["workItemId", "title", "status", "actions", "tabs", "stepTimeline", "sidebarExtra", "hideApprovalTree", "fillHeight"],
      pitfalls: [
        "Mặc định chia ngang 80% / 20% với thanh kéo `16px` (`DEFAULT_LEFT_PERCENT=80`, `RESIZER_HIT_WIDTH=16`) khi `!hideApprovalTree || sidebarExtra`; tắt cả hai thì cột chính lấy `100%`.",
        "`tabs` của component này render `<Button>`, không render `role='tablist'` (`work-item-detail-layout.tsx:241-268`).",
      ],
    },
    {
      name: "MasterDetailLayout",
      category: "layout",
      path: "frontend/shared/components/master-detail-layout.tsx",
      importPath: "@shared/components/master-detail-layout",
      keyProps: ["header", "main", "detail", "detailSelectionKey", "initialMainRatio", "minPanelHeight"],
      pitfalls: [
        "Chia **chiều dọc** (`DIVIDER_HEIGHT=28`, `minPanelHeight=140`), nên chiều ngang bảng `main` vẫn giữ nguyên 100% vùng nội dung.",
        "Hỗ trợ `MasterDetailBulkSelectionContext` tự ẩn pane chi tiết khi chọn nhiều dòng.",
      ],
    },
    {
      name: "ReportLayout & ReportPanel",
      category: "layout",
      path: "frontend/shared/components/report-layout.tsx",
      importPath: "@shared/components/report-layout",
      keyProps: ["activeTab", "onTabChange", "toolbarProps", "contentLoading", "ReportPanel", "ReportSummaryTable", "ReportDetailTable"],
      pitfalls: [
        "`ReportPanel` có `min-h-[280px]`; `ReportSummaryTable` tắt phân trang/sắp xếp là chủ đích.",
        "KNOWN LEGACY CAVEAT (`report-layout.tsx:225-237`): `ReportMetricCard` hiện có bảng tone màu Tailwind cứng (`emerald`/`blue`/`amber`).",
      ],
    },
    {
      name: "CustomSelect",
      category: "form",
      path: "frontend/shared/components/custom/custom-select.tsx",
      importPath: "@shared/components/custom/custom-select",
      keyProps: ["options", "value", "onChangeValue", "clearable", "placeholder", "loading"],
      pitfalls: [
        "Dùng **`onChangeValue`** (KHÔNG phải `onValueChange` như Radix/LazyCombobox), `clearable=true` mặc định và dùng `ALL_SENTINEL='__ALL__'` (`custom-select.tsx:18,32,44`).",
      ],
    },
    {
      name: "LazyCombobox",
      category: "form",
      path: "frontend/shared/components/lazy-combobox.tsx",
      importPath: "@shared/components/lazy-combobox",
      keyProps: ["entityCode | optionsQuery", "value", "onValueChange", "onSelectOption", "selectedOption", "valueField", "extraFilters"],
      pitfalls: [
        "File đặt tại `frontend/shared/components/lazy-combobox.tsx` (KHÔNG nằm trong `custom/`).",
        "Khi edit bản ghi có sẵn giá trị, bắt buộc truyền `selectedOption` (`{ value, label, code }`) để hiển thị nhãn ngay và không gọi dư API.",
      ],
    },
    {
      name: "QueryStateGate",
      category: "state",
      path: "frontend/shared/components/query-state-gate.tsx",
      importPath: "@shared/components/query-state-gate",
      keyProps: ["query", "selected", "children", "emptyMessage"],
      pitfalls: [
        "Đặt tại `frontend/shared/components/query-state-gate.tsx`; kiểm `selected`/dữ liệu trước `isLoading` để không treo skeleton khi đã có cache.",
      ],
    },
    {
      name: "Button, NumericInput, Dialog, Sheet, DeleteConfirm",
      category: "form",
      path: "frontend/shared/ui/button.tsx",
      importPath: "@shared/ui/button",
      keyProps: ["Button (đã có whitespace-nowrap)", "NumericInput", "Dialog", "Sheet", "PopConfirm", "DeleteConfirm"],
      pitfalls: [
        "`Button` chuẩn đã bao gồm `whitespace-nowrap` (`ui/button.tsx:9`), không cần tự lặp ở callsite.",
        "Luôn dùng `NumericInput` thay `<input type='number'>`, dùng `CustomSelect`/`LazyCombobox` thay `<select>`.",
      ],
    },
  ];

  const primitives = [];
  for (const item of candidates) {
    if (category !== "all" && item.category !== category) continue;
    const absPath = join(root, item.path);
    primitives.push({
      ...item,
      existsOnDisk: existsSync(absPath),
    });
  }

  return {
    status: "confirmed",
    rootSharedExists: true,
    primitives,
  };
}

function readHorizontalConstants(root) {
  const defaults = {
    parentCollapsed: 66,
    parentExpanded: 262,
    childSidebarPx: 256,
    workItemLeftPercent: 80,
    workItemResizerWidth: 16,
    minActionColumnWidth: 72,
    sourceBacked: false,
  };
  try {
    const sbPath = join(root, "frontend", "shared", "components", "layout", "parent-sidebar-constants.ts");
    const wiPath = join(root, "frontend", "shared", "components", "work-item-detail-layout.tsx");
    const raPath = join(root, "frontend", "shared", "components", "custom", "table-row-actions.tsx");
    if (existsSync(sbPath) && existsSync(wiPath) && existsSync(raPath)) {
      const sb = readFileSync(sbPath, "utf8");
      const wi = readFileSync(wiPath, "utf8");
      const ra = readFileSync(raPath, "utf8");
      const pc = sb.match(/PARENT_SIDEBAR_WIDTH_COLLAPSED\s*=\s*(\d+)/);
      const pe = sb.match(/PARENT_SIDEBAR_WIDTH_EXPANDED\s*=\s*(\d+)/);
      const cs = sb.match(/CHILD_SIDEBAR_WIDTH\s*=\s*['"](\d+)rem['"]/);
      const lp = wi.match(/DEFAULT_LEFT_PERCENT\s*=\s*(\d+)/);
      const rw = wi.match(/RESIZER_HIT_WIDTH\s*=\s*(\d+)/);
      const mw = ra.match(/MIN_ROW_ACTION_COLUMN_WIDTH\s*=\s*(\d+)/);
      if (pc) defaults.parentCollapsed = Number(pc[1]);
      if (pe) defaults.parentExpanded = Number(pe[1]);
      if (cs) defaults.childSidebarPx = Number(cs[1]) * 16;
      if (lp) defaults.workItemLeftPercent = Number(lp[1]);
      if (rw) defaults.workItemResizerWidth = Number(rw[1]);
      if (mw) defaults.minActionColumnWidth = Number(mw[1]);
      defaults.sourceBacked = true;
    }
  } catch {
    /* fallback to defaults with sourceBacked=false */
  }
  return defaults;
}

export function calculateViewportBudget(input = {}, rootInput = null) {
  const root = rootInput ? resolve(rootInput) : findRepoRoot();
  const c = readHorizontalConstants(root);
  const layout = input.layout || "list";
  const viewportWidth = Number(input.viewportWidth ?? 1440);
  const viewportHeight = Number(input.viewportHeight ?? 900);
  const zoomExplicit = input.zoomPercent !== undefined && input.zoomPercent !== null;
  const zoomPercent = zoomExplicit
    ? Number(input.zoomPercent)
    : viewportWidth < 1366 || viewportHeight < 768
      ? 70
      : 100;

  if (!Number.isFinite(viewportWidth) || viewportWidth <= 0 || !Number.isFinite(zoomPercent) || zoomPercent <= 0) {
    return { status: "confirmed", verdict: "unknown", reason: "viewportWidth và zoomPercent phải là số dương hữu hạn." };
  }

  const parentSidebarExpanded = Boolean(input.parentSidebarExpanded ?? false);
  const childSidebarOpen = input.childSidebarOpen !== false;
  const contentPaddingX = Number(input.contentPaddingX ?? 40);
  const zoomScale = zoomPercent / 100;
  const logicalWidth = Math.round(viewportWidth / zoomScale);
  const logicalHeight = Number.isFinite(viewportHeight) ? Math.round(viewportHeight / zoomScale) : null;

  const parentWidth = parentSidebarExpanded ? c.parentExpanded : c.parentCollapsed;
  const childWidth = childSidebarOpen ? c.childSidebarPx : 0;
  const pageContentWidth =
    layout === "dialog"
      ? Number(input.dialogMaxWidth ?? 512)
      : layout === "sheet"
        ? Math.round(logicalWidth * Number(input.sheetWidthRatio ?? 0.75))
        : Math.max(0, logicalWidth - parentWidth - childWidth - contentPaddingX);

  let mainWidth = pageContentWidth;
  if (layout === "detail-with-timeline") {
    const hasSide = input.hasApprovalTree !== false || Boolean(input.hasSidebarExtra);
    const ratio = Number(input.leftRatio ?? c.workItemLeftPercent / 100);
    mainWidth = hasSide ? Math.round((pageContentWidth - c.workItemResizerWidth) * Math.min(0.9, Math.max(0.2, ratio))) : pageContentWidth;
  }

  // Row actions width theo ActionStack (`16 + sum + overflow(32) + gaps`)
  let actionColumnWidth = 0;
  let invalidActionReason = null;
  const rawActions = Array.isArray(input.rowActions) ? input.rowActions.filter((a) => !a?.hidden) : [];
  if (rawActions.length > 0) {
    const defaultCap = mainWidth < 480 ? 1 : mainWidth < 768 ? 2 : 3;
    const cap = Math.max(1, Math.floor(Number(input.maxVisibleRowActions ?? defaultCap)));
    let customCount = 0;
    for (const a of rawActions) {
      if (a.hasCustomElement) {
        if (a.width === undefined || !Number.isFinite(Number(a.width)) || Number(a.width) <= 0) {
          invalidActionReason = `Row action '${a.key || "unknown"}' có custom element nhưng thiếu width dương hữu hạn (ActionStack sẽ throw Error).`;
          break;
        }
        customCount++;
      }
    }
    if (!invalidActionReason) {
      const overflowNeeded = rawActions.length > cap && customCount < rawActions.length;
      const maxStandardPrimary = overflowNeeded ? Math.max(0, cap - customCount - 1) : rawActions.length;
      let stdCount = 0;
      const primary = [];
      for (const a of rawActions) {
        if (a.hasCustomElement) primary.push(a);
        else if (stdCount < maxStandardPrimary) {
          primary.push(a);
          stdCount++;
        }
      }
      const sumW = primary.reduce((acc, a) => acc + Number(a.width ?? 32), 0);
      const count = primary.length + (overflowNeeded ? 1 : 0);
      const computed = 16 + sumW + (overflowNeeded ? 32 : 0) + Math.max(0, count - 1) * 4;
      actionColumnWidth = Math.max(c.minActionColumnWidth, Number(input.actionColumnWidthOverride ?? 0), computed);
    }
  }

  const cols = Array.isArray(input.columns) ? input.columns.filter((col) => !col?.hidden) : [];
  const dataColumnsWidth = cols.reduce((acc, col) => acc + Number(col.minWidth ?? col.width ?? 120), 0);
  const utilityWidth = (input.hasSelection ? 40 : 0) + (input.hasExpander ? 36 : 0);
  const totalRequiredWidth = utilityWidth + dataColumnsWidth + actionColumnWidth;

  let verdict = "unknown";
  if (invalidActionReason) verdict = "invalid_action_config";
  else if (cols.length === 0 && rawActions.length === 0) verdict = mainWidth > 0 ? "fits" : "clips";
  else if (totalRequiredWidth <= mainWidth) verdict = "fits";
  else if (input.allowHorizontalTableScroll !== false) verdict = "requires_table_scroll";
  else verdict = "clips";

  const heightEstimate =
    layout === "master-detail"
      ? input.measuredContainerHeight
        ? {
            measuredContainerHeight: Number(input.measuredContainerHeight),
            mainRatio: Number(input.mainHeightRatio ?? 0.7),
            note: "Ước lượng theo measuredContainerHeight truyền vào.",
          }
        : "unknown (thiếu measuredContainerHeight thực tế)"
      : "chỉ ước lượng chiều ngang; chiều cao phụ thuộc DOM trình duyệt";

  return {
    status: "confirmed",
    estimate_only: true,
    verdict,
    reason: invalidActionReason || undefined,
    metrics: {
      viewportWidth,
      viewportHeight,
      zoomPercent,
      logicalWidth,
      logicalHeight,
      pageContentWidth,
      mainWidth,
      utilityWidth,
      actionColumnWidth,
      dataColumnsWidth,
      totalRequiredWidth,
      remainingPx: mainWidth - totalRequiredWidth,
      heightEstimate,
    },
    assumptions: [
      c.sourceBacked
        ? "Hằng số layout đọc trực tiếp từ parent-sidebar-constants.ts, work-item-detail-layout.tsx, table-row-actions.tsx."
        : "Dùng hằng số mặc định Cogain do không có frontend/shared trong thư mục làm việc.",
      zoomExplicit
        ? `Dùng zoomPercent=${zoomPercent}% do caller truyền.`
        : `Suy diễn zoomPercent=${zoomPercent}% theo quy tắc use-zoom.tsx (<1366px hoặc <768px -> 70%, ngược lại 100%).`,
      "Kết quả là ước lượng tĩnh chiều ngang theo giả định 1rem=16px, chưa trừ thanh cuộn dọc nếu có; KHÔNG thay thế auditUiSurface trên trình duyệt.",
    ],
  };
}

function getLineSet(changedLinesInput) {
  if (!changedLinesInput) return null;
  if (changedLinesInput instanceof Set) return changedLinesInput;
  if (Array.isArray(changedLinesInput)) return new Set(changedLinesInput.map(Number));
  return null;
}

function getAttrValueText(ts, attr, sourceFile) {
  if (!attr.initializer) return { present: true, kind: "boolean_true", text: "true" };
  if (ts.isStringLiteral(attr.initializer) || ts.isNoSubstitutionTemplateLiteral(attr.initializer)) {
    return { present: true, kind: "string", text: attr.initializer.text };
  }
  if (ts.isJsxExpression(attr.initializer)) {
    const expr = attr.initializer.expression;
    if (!expr) return { present: true, kind: "empty", text: "" };
    const text = expr.getText(sourceFile).trim();
    if (expr.kind === ts.SyntaxKind.UndefinedKeyword || text === "undefined" || text === "null" || text === "false") {
      return { present: false, kind: "falsy", text };
    }
    return { present: true, kind: "expr", text, expr };
  }
  return { present: true, kind: "other", text: attr.initializer.getText(sourceFile) };
}

function auditSingleTsxAst(ts, relPath, code, changedLines) {
  const sourceFile = ts.createSourceFile(relPath, code, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  if (Array.isArray(sourceFile.parseDiagnostics) && sourceFile.parseDiagnostics.length > 0) {
    return { status: "incomplete", findings: [] };
  }

  const findings = [];
  const lineAllowed = (line) => !changedLines || changedLines.has(line);
  const addFinding = (rule_id, severity, confidence, line, message, snippet) => {
    if (!lineAllowed(line)) return;
    findings.push({
      rule_id,
      severity,
      confidence,
      file: relPath,
      line,
      message,
      evidence: String(snippet || "").trim().slice(0, 140),
    });
  };

  let isReactPdf = false;
  const resizableTableNames = new Set(["ResizableWrapTable"]);
  const tableWithFetchingSupport = new Set(["CustomTable", "ReportDetailTable"]);
  const isSharedFile = relPath.startsWith("frontend/shared/");

  for (const stmt of sourceFile.statements) {
    if (ts.isImportDeclaration(stmt) && ts.isStringLiteral(stmt.moduleSpecifier)) {
      const mod = stmt.moduleSpecifier.text;
      if (mod.includes("@react-pdf/renderer")) isReactPdf = true;
      const clause = stmt.importClause;
      if (clause?.namedBindings && ts.isNamedImports(clause.namedBindings)) {
        for (const spec of clause.namedBindings.elements) {
          const imported = (spec.propertyName || spec.name).text;
          const local = spec.name.text;
          if (mod.includes("resizable-wrap-table") && imported === "ResizableWrapTable") {
            resizableTableNames.add(local);
          }
          if ((mod.includes("custom-table") || mod.includes("report-layout")) && (imported === "CustomTable" || imported === "ReportDetailTable")) {
            tableWithFetchingSupport.add(local);
          }
        }
      }
    }
  }

  function containsJsx(node) {
    let found = false;
    function walk(n) {
      if (found) return;
      if (ts.isJsxElement(n) || ts.isJsxSelfClosingElement(n) || ts.isJsxFragment(n)) {
        found = true;
        return;
      }
      ts.forEachChild(n, walk);
    }
    walk(node);
    return found;
  }

  const jsxTagNamesUsed = new Set();
  function collectTags(n) {
    if (ts.isJsxOpeningElement(n) || ts.isJsxSelfClosingElement(n)) {
      jsxTagNamesUsed.add(n.tagName.getText(sourceFile));
    }
    ts.forEachChild(n, collectTags);
  }
  collectTags(sourceFile);

  function checkColorLiterals(text, line) {
    if (isReactPdf || isSharedFile) return;
    const twMatches = text.match(HARD_TAILWIND_COLOR_RE);
    if (twMatches && twMatches.length > 0) {
      addFinding(
        "palette-hardcoded-color",
        "warning",
        "heuristic",
        line,
        `Chứa màu Tailwind cứng (${[...new Set(twMatches)].slice(0, 3).join(", ")}); ưu tiên token semantic (--primary, --destructive, --muted-foreground, --border).`,
        text
      );
      return;
    }
    const litMatches = text.match(LITERAL_COLOR_RE);
    if (litMatches && litMatches.length > 0) {
      addFinding(
        "palette-hardcoded-color",
        "warning",
        "heuristic",
        line,
        `Chứa mã màu literal (${[...new Set(litMatches)].slice(0, 3).join(", ")}) ngoài CSS token của app.`,
        text
      );
    }
  }

  function visit(node, parentComponentDepth = 0) {
    let nextDepth = parentComponentDepth;
    if (
      (ts.isFunctionDeclaration(node) || ts.isArrowFunction(node) || ts.isFunctionExpression(node)) &&
      node.body
    ) {
      let fnName = "";
      if (ts.isFunctionDeclaration(node) && node.name) fnName = node.name.text;
      else if (node.parent && ts.isVariableDeclaration(node.parent) && ts.isIdentifier(node.parent.name)) {
        fnName = node.parent.name.text;
      }
      const isPascal = /^[A-Z][A-Za-z0-9]*$/.test(fnName);
      if (isPascal && containsJsx(node.body)) {
        if (parentComponentDepth >= 1 && jsxTagNamesUsed.has(fnName)) {
          const lc = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile));
          addFinding(
            "inline-component-in-render",
            "broken",
            "confirmed",
            lc.line + 1,
            `Component '${fnName}' được khai báo bên trong thân component cha và mount như <${fnName} />; sẽ bị unmount/mất focus mỗi lần re-render.`,
            fnName
          );
        }
        nextDepth = parentComponentDepth + 1;
      }
    }

    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const tagName = node.tagName.getText(sourceFile);
      const attrs = node.attributes.properties;
      const isSvgGeom = /^(svg|path|rect|circle|ellipse|line|polygon|polyline|stop|linearGradient|radialGradient)$/i.test(tagName);

      if (resizableTableNames.has(tagName)) {
        for (const prop of attrs) {
          if (ts.isJsxAttribute(prop) && prop.name.text === "footer") {
            const val = getAttrValueText(ts, prop, sourceFile);
            if (val.present) {
              const lc = sourceFile.getLineAndCharacterOfPosition(prop.getStart(sourceFile));
              addFinding(
                "resizable-table-footer-outside-table",
                "broken",
                "confirmed",
                lc.line + 1,
                "`ResizableWrapTable` prop `footer=` hiện render `<tfoot>` nằm ngoài `</table>` (`resizable-wrap-table.tsx:1554`). Tránh dùng ở mã mới; dùng `CustomTable enableFooter` hoặc summary ngoài bảng.",
                prop.getText(sourceFile)
              );
            }
          }
        }
      }

      if (tableWithFetchingSupport.has(tagName)) {
        let loadingAttr = null;
        let hasFetchingAttr = false;
        for (const prop of attrs) {
          if (!ts.isJsxAttribute(prop)) continue;
          if (prop.name.text === "fetching") hasFetchingAttr = true;
          if (prop.name.text === "loading") loadingAttr = prop;
        }
        if (loadingAttr && !hasFetchingAttr) {
          const val = getAttrValueText(ts, loadingAttr, sourceFile);
          if (
            val.present &&
            /\bisFetching\b/.test(val.text) &&
            !/\bisLoading\b/.test(val.text) &&
            !/!\s*[A-Za-z0-9_.]+\s*&&/.test(val.text)
          ) {
            const lc = sourceFile.getLineAndCharacterOfPosition(loadingAttr.getStart(sourceFile));
            addFinding(
              "table-loading-uses-isfetching",
              "warning",
              "confirmed",
              lc.line + 1,
              `\`${tagName}\` truyền \`loading={${val.text}}\` làm xóa trắng dữ liệu thành skeleton khi refetch; tách \`loading={query.isLoading} fetching={query.isFetching}\`.`,
              loadingAttr.getText(sourceFile)
            );
          }
        }
      }

      if (!isSvgGeom) {
        for (const prop of attrs) {
          if (!ts.isJsxAttribute(prop) || !prop.initializer) continue;
          const attrName = prop.name.text;
          if (attrName === "className" || attrName === "style") {
            const checkLiteralStrings = (subNode) => {
              if (ts.isStringLiteral(subNode) || ts.isNoSubstitutionTemplateLiteral(subNode)) {
                const lc = sourceFile.getLineAndCharacterOfPosition(subNode.getStart(sourceFile));
                checkColorLiterals(subNode.text, lc.line + 1);
              } else {
                ts.forEachChild(subNode, checkLiteralStrings);
              }
            };
            checkLiteralStrings(prop.initializer);
          }
        }
      }
    }

    ts.forEachChild(node, (child) => visit(child, nextDepth));
  }

  visit(sourceFile, 0);
  return { status: "ok", findings };
}

function auditSingleTsxDegradedRegex(relPath, code, changedLines) {
  if (/from\s+['"]@react-pdf\/renderer['"]/.test(code) || relPath.startsWith("frontend/shared/")) {
    return [];
  }
  const findings = [];
  const lines = code.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const lineNo = i + 1;
    if (changedLines && !changedLines.has(lineNo)) continue;
    const line = lines[i];
    if (!/className=/.test(line)) continue;
    const m = line.match(HARD_TAILWIND_COLOR_RE);
    if (m && m.length > 0) {
      findings.push({
        rule_id: "palette-hardcoded-color",
        severity: "warning",
        confidence: "heuristic",
        file: relPath,
        line: lineNo,
        message: `[degraded-regex] Có thể chứa màu Tailwind cứng (${[...new Set(m)].slice(0, 3).join(", ")}).`,
        evidence: line.trim().slice(0, 140),
      });
    }
  }
  return findings;
}

export function auditTsxUx({
  paths = [],
  root: inputRoot,
  contentOverrides = {},
  changedLinesByFile = {},
  confirmedOnly = false,
  maxFindings = 25,
} = {}) {
  const root = inputRoot ? resolve(inputRoot) : findRepoRoot();
  const absOrRel = (Array.isArray(paths) ? paths : [paths]).filter(Boolean);
  if (absOrRel.length === 0) {
    return { status: "not_applicable", parser_mode: "none", skipped_rules: [], findings: [] };
  }

  const ts = loadTypeScript(root, absOrRel);
  const parserMode = ts ? "typescript-ast" : "degraded-regex";
  const allFindings = [];
  const fileStatuses = [];

  for (const rawPath of absOrRel) {
    const abs = isAbsolute(rawPath) ? resolve(rawPath) : resolve(root, rawPath);
    const rel = relative(root, abs).replace(/\\/g, "/");
    if (!/\.(?:tsx|jsx)$/i.test(rel)) {
      fileStatuses.push({ file: rel, status: "not_applicable" });
      continue;
    }
    let code = typeof contentOverrides[abs] === "string"
      ? contentOverrides[abs]
      : typeof contentOverrides[rel] === "string"
        ? contentOverrides[rel]
        : null;
    if (code === null) {
      if (!existsSync(abs)) {
        fileStatuses.push({ file: rel, status: "not_applicable" });
        continue;
      }
      code = readFileSync(abs, "utf8");
    }

    const lineSet = getLineSet(changedLinesByFile[abs] ?? changedLinesByFile[rel]);
    if (ts) {
      const res = auditSingleTsxAst(ts, rel, code, lineSet);
      fileStatuses.push({ file: rel, status: res.status });
      allFindings.push(...res.findings);
    } else {
      fileStatuses.push({ file: rel, status: "degraded" });
      allFindings.push(...auditSingleTsxDegradedRegex(rel, code, lineSet));
    }
  }

  const hasIncomplete = fileStatuses.some((f) => f.status === "incomplete");
  const allNotApplicable = fileStatuses.length > 0 && fileStatuses.every((f) => f.status === "not_applicable");
  let overallStatus = "ok";
  if (allNotApplicable) overallStatus = "not_applicable";
  else if (!ts) overallStatus = "degraded";
  else if (hasIncomplete && allFindings.length === 0) overallStatus = "incomplete";

  const filteredFindings = confirmedOnly
    ? allFindings.filter((f) => f.confidence === "confirmed")
    : allFindings;

  // Luôn ưu tiên lỗi confirmed + broken trước heuristic/warning để không bao giờ bị đẩy mất khi cắt giới hạn.
  const severityRank = { broken: 0, warning: 1, info: 2 };
  const confidenceRank = { confirmed: 0, heuristic: 1 };
  const sortedFindings = [...filteredFindings].sort(
    (a, b) =>
      (confidenceRank[a.confidence] ?? 9) - (confidenceRank[b.confidence] ?? 9) ||
      (severityRank[a.severity] ?? 9) - (severityRank[b.severity] ?? 9)
  );

  return {
    status: overallStatus,
    parser_mode: parserMode,
    skipped_rules: ts ? [] : ALL_RAW_COLOR_RULES.filter((r) => r !== "palette-hardcoded-color"),
    fileStatuses,
    totalFindings: sortedFindings.length,
    findings: sortedFindings.slice(0, Math.max(1, Number(maxFindings) || 25)),
  };
}

export function validateUxBlueprint({ blueprint, root: inputRoot } = {}, rootFallback = null) {
  const root = inputRoot ? resolve(inputRoot) : rootFallback ? resolve(rootFallback) : findRepoRoot();
  if (!blueprint || typeof blueprint !== "object") {
    return {
      status: "confirmed",
      pre_code_blueprint: true,
      schema_valid: false,
      errors: ["blueprint phải là JSON object."],
    };
  }
  const errors = [];
  for (const field of ["user_goal", "screen_archetype", "app", "layout", "primary_actions"]) {
    if (!blueprint[field] || (Array.isArray(blueprint[field]) && blueprint[field].length === 0)) {
      errors.push(`Thiếu trường bắt buộc '${field}'.`);
    }
  }
  const states = blueprint.states || {};
  const missingStates = ["loading", "empty", "error"].filter((s) => !states[s]);
  if (missingStates.length > 0) {
    errors.push(`Thiếu mô tả xử lý trạng thái: ${missingStates.join(", ")}.`);
  }

  const palette = blueprint.app ? inspectAppPalette({ app: blueprint.app, root }) : null;
  if (palette?.error) errors.push(palette.error);

  const budget = calculateViewportBudget(
    {
      layout: blueprint.layout,
      ...(blueprint.viewport_budget_input || {}),
    },
    root
  );
  if (budget.verdict === "invalid_action_config" || budget.verdict === "clips") {
    errors.push(`Viewport budget không đạt (${budget.verdict}): ${budget.reason || `thiếu ${Math.abs(budget.metrics?.remainingPx ?? 0)}px`}`);
  }

  return {
    status: palette?.status === "not_applicable" && !existsSync(join(root, "frontend")) ? "not_applicable" : "confirmed",
    pre_code_blueprint: true,
    note: "Đây là cổng thiết kế tĩnh trước khi code, KHÔNG phải UI_GATE: PASS trên DOM/trình duyệt.",
    schema_valid: errors.length === 0,
    errors,
    palette_anomalies: palette?.apps?.[0]?.anomalies ?? [],
    budget,
  };
}

export function formatFindingsCompact(auditResult, limit = 5) {
  if (!auditResult || !Array.isArray(auditResult.findings) || auditResult.findings.length === 0) return "";
  const chosen = auditResult.findings.slice(0, limit);
  const lines = chosen.map((f) => `- [${f.confidence}:${f.severity}] ${f.file}:${f.line} (${f.rule_id}): ${f.message}`);
  let out = lines.join("\n");
  if (out.length > 580) out = `${out.slice(0, 577)}...`;
  return out;
}
