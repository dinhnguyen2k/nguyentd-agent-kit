import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, isAbsolute, join } from "node:path";

let cachedTs = null;

export function loadTypeScriptForTarget(targetRoot, samplePaths = []) {
  if (cachedTs) return cachedTs;
  const anchors = [
    ...samplePaths.map((p) => (isAbsolute(p) ? p : join(targetRoot, p))),
    join(targetRoot, "frontend", "shared", "package.json"),
    join(targetRoot, "frontend", "bizdoc", "package.json"),
    join(targetRoot, "frontend", "erp", "package.json"),
    join(targetRoot, "package.json"),
  ];
  for (const anchor of anchors) {
    try {
      const target = existsSync(anchor) ? anchor : dirname(anchor);
      if (!existsSync(target)) continue;
      const pkgAnchor =
        existsSync(anchor) && statSync(anchor).isFile() ? anchor : join(target, "package.json");
      if (!existsSync(pkgAnchor)) continue;
      const req = createRequire(pkgAnchor);
      const tsPath = req.resolve("typescript");
      cachedTs = req(tsPath);
      return cachedTs;
    } catch {
      /* try next anchor */
    }
  }
  const feDir = join(targetRoot, "frontend");
  if (existsSync(feDir)) {
    try {
      for (const entry of readdirSync(feDir, { withFileTypes: true })) {
        if (!entry.isDirectory()) continue;
        const pkg = join(feDir, entry.name, "package.json");
        if (!existsSync(pkg)) continue;
        try {
          const req = createRequire(pkg);
          const tsPath = req.resolve("typescript");
          cachedTs = req(tsPath);
          return cachedTs;
        } catch {
          /* skip app */
        }
      }
    } catch {
      /* ignore */
    }
  }
  return null;
}

const TARGET_COMPONENTS = new Set(["CustomTable", "ReportDetailTable"]);
const QUERY_RECEIVER_RE = /^(?:q|query|.*Query)$/;

function isSimpleQueryReceiver(ts, node) {
  if (!node) return false;
  if (ts.isIdentifier(node)) return QUERY_RECEIVER_RE.test(node.text);
  if (ts.isPropertyAccessExpression(node)) {
    return QUERY_RECEIVER_RE.test(node.name.text) && isAnySimpleChain(ts, node.expression);
  }
  return false;
}

function isAnySimpleChain(ts, node) {
  if (ts.isIdentifier(node)) return true;
  if (ts.isPropertyAccessExpression(node)) return isAnySimpleChain(ts, node.expression);
  return false;
}

function collectImportedTableComponents(ts, sf) {
  const imported = new Set();
  for (const stmt of sf.statements) {
    if (!ts.isImportDeclaration(stmt) || !stmt.importClause?.namedBindings) continue;
    if (!ts.isNamedImports(stmt.importClause.namedBindings)) continue;
    for (const el of stmt.importClause.namedBindings.elements) {
      const localName = el.name.text;
      if (TARGET_COMPONENTS.has(localName)) imported.add(localName);
    }
  }
  return imported;
}

function getTagNameText(ts, tagName) {
  if (ts.isIdentifier(tagName)) return tagName.text;
  if (ts.isPropertyAccessExpression(tagName)) return tagName.name.text;
  return null;
}

function getLineAndCol(sf, pos) {
  const lc = sf.getLineAndCharacterOfPosition(pos);
  return { line: lc.line + 1, column: lc.character + 1 };
}

function hasCommentsInside(ts, sourceText, start, end) {
  const ranges = [
    ...(ts.getLeadingCommentRanges(sourceText, start) || []),
    ...(ts.getTrailingCommentRanges(sourceText, start) || []),
  ];
  for (const r of ranges) {
    if (r.pos >= start && r.end <= end) return true;
  }
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, ts.LanguageVariant.TSX, sourceText.slice(start, end));
  let tok = scanner.scan();
  while (tok !== ts.SyntaxKind.EndOfFileToken) {
    if (
      tok === ts.SyntaxKind.SingleLineCommentTrivia ||
      tok === ts.SyntaxKind.MultiLineCommentTrivia
    ) {
      return true;
    }
    tok = scanner.scan();
  }
  return false;
}

function stripBom(text) {
  return text.startsWith("\uFEFF") ? text.slice(1) : text;
}

export function applyTextEdits(sourceText, edits) {
  const ordered = [...edits].sort((a, b) => b.start - a.start || b.end - a.end);
  let lastStart = Infinity;
  let out = sourceText;
  for (const edit of ordered) {
    if (edit.end > lastStart) {
      throw new Error(`Overlapping edit at ${edit.start}..${edit.end}`);
    }
    out = out.slice(0, edit.start) + edit.newText + out.slice(edit.end);
    lastStart = edit.start;
  }
  return out;
}

export const transform = {
  id: "query-initial-loading",
  description:
    "Tách loading={q.isFetching} thành loading={q.isLoading} fetching={q.isFetching} trên CustomTable và ReportDetailTable khi binding đơn giản, an toàn và chưa có prop fetching.",
  extensions: [".tsx", ".jsx"],

  plan({ ts, filePath, relPath, sourceText }) {
    const cleanText = stripBom(sourceText);
    const kind = filePath.endsWith(".jsx") ? ts.ScriptKind.JSX : ts.ScriptKind.TSX;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    const offsetDelta = sourceText.length - cleanText.length;

    const parseErrors = sf.parseDiagnostics || [];
    if (parseErrors.length > 0) {
      return {
        edits: [],
        findings: [],
        skipped: [
          {
            file: relPath,
            line: 1,
            reason: `parse_diagnostics(${parseErrors.length})`,
          },
        ],
      };
    }

    const edits = [];
    const findings = [];
    const skipped = [];
    const importedComponents = collectImportedTableComponents(ts, sf);

    function visitOpeningLike(el) {
      const tagName = getTagNameText(ts, el.tagName);
      if (!tagName || !TARGET_COMPONENTS.has(tagName) || !importedComponents.has(tagName)) return;

      const props = el.attributes?.properties || [];
      let loadingAttr = null;
      let hasFetchingAttr = false;
      let hasSpreadAfterLoading = false;

      for (const prop of props) {
        if (ts.isJsxSpreadAttribute(prop)) {
          if (loadingAttr) hasSpreadAfterLoading = true;
          continue;
        }
        if (!ts.isJsxAttribute(prop)) continue;
        const name = prop.name.text;
        if (name === "fetching") {
          hasFetchingAttr = true;
        } else if (name === "loading") {
          loadingAttr = prop;
        }
      }

      if (!loadingAttr) return;
      const loc = getLineAndCol(sf, loadingAttr.getStart(sf));

      if (hasFetchingAttr) {
        skipped.push({
          file: relPath,
          line: loc.line,
          component: tagName,
          reason: "already_has_fetching_prop",
        });
        return;
      }

      if (hasSpreadAfterLoading) {
        skipped.push({
          file: relPath,
          line: loc.line,
          component: tagName,
          reason: "spread_after_loading_may_shadow_fetching",
        });
        return;
      }

      const init = loadingAttr.initializer;
      if (!init || !ts.isJsxExpression(init) || !init.expression) {
        skipped.push({
          file: relPath,
          line: loc.line,
          component: tagName,
          reason: "non_expression_loading_prop",
        });
        return;
      }

      const expr = init.expression;
      if (!ts.isPropertyAccessExpression(expr) || expr.name.text !== "isFetching") {
        // Also flag if isFetching appears nested inside a compound expression for agent awareness.
        const rawExpr = expr.getText(sf);
        if (/\bisFetching\b/.test(rawExpr)) {
          skipped.push({
            file: relPath,
            line: loc.line,
            component: tagName,
            expression: rawExpr,
            reason: "compound_or_conditional_isFetching_expression",
          });
        }
        return;
      }

      if (!isSimpleQueryReceiver(ts, expr.expression)) {
        skipped.push({
          file: relPath,
          line: loc.line,
          component: tagName,
          expression: expr.getText(sf),
          reason: "complex_receiver_expression",
        });
        return;
      }

      const attrStart = loadingAttr.getStart(sf);
      const attrEnd = loadingAttr.getEnd();
      if (hasCommentsInside(ts, cleanText, attrStart, attrEnd)) {
        skipped.push({
          file: relPath,
          line: loc.line,
          component: tagName,
          reason: "comment_inside_loading_attribute_span",
        });
        return;
      }

      const receiverText = expr.expression.getText(sf);
      const replacement = `loading={${receiverText}.isLoading} fetching={${receiverText}.isFetching}`;
      const original = cleanText.slice(attrStart, attrEnd);
      if (original === replacement) return;

      edits.push({
        start: attrStart + offsetDelta,
        end: attrEnd + offsetDelta,
        newText: replacement,
        line: loc.line,
      });
      findings.push({
        file: relPath,
        line: loc.line,
        component: tagName,
        receiver: receiverText,
        before: original,
        after: replacement,
      });
    }

    function walk(node) {
      if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
        visitOpeningLike(node);
      }
      ts.forEachChild(node, walk);
    }
    walk(sf);

    return { edits, findings, skipped };
  },

  verifySyntax({ ts, filePath, nextText }) {
    const cleanText = stripBom(nextText);
    const kind = filePath.endsWith(".jsx") ? ts.ScriptKind.JSX : ts.ScriptKind.TSX;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    return (sf.parseDiagnostics || []).length === 0;
  },
};

export function readFileVersionMeta(filePath) {
  return readFileSync(filePath, "utf8");
}
