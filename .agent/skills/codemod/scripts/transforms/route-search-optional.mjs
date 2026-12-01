function stripBom(text) {
  return text.startsWith("\uFEFF") ? text.slice(1) : text;
}

function hasCommentsInside(ts, sourceText, start, end) {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, ts.LanguageVariant.TSX, sourceText.slice(start, end));
  let tok = scanner.scan();
  while (tok !== ts.SyntaxKind.EndOfFileToken) {
    if (tok === ts.SyntaxKind.SingleLineCommentTrivia || tok === ts.SyntaxKind.MultiLineCommentTrivia) return true;
    tok = scanner.scan();
  }
  return false;
}

function inspectZodChain(ts, expr) {
  const steps = [];
  let cur = expr;
  while (ts.isCallExpression(cur) && ts.isPropertyAccessExpression(cur.expression)) {
    steps.unshift({ name: cur.expression.name.text, call: cur });
    cur = cur.expression.expression;
  }
  return { rootIsZ: ts.isIdentifier(cur) && cur.text === "z", steps };
}

function hasSearchOwnerInAncestors(ts, node) {
  let cur = node.parent;
  while (cur) {
    let name = "";
    if (ts.isVariableDeclaration(cur) && ts.isIdentifier(cur.name)) name = cur.name.text;
    else if (ts.isPropertyAssignment(cur) && (ts.isIdentifier(cur.name) || ts.isStringLiteral(cur.name))) name = cur.name.text;
    else if (ts.isFunctionDeclaration(cur) && cur.name) name = cur.name.text;
    if (name && /(?:^|[^a-z])search|(?<=[a-z0-9])Search|validateSearch/.test(name)) return true;
    cur = cur.parent;
  }
  return false;
}

const DISALLOWED_PRIOR_METHODS = new Set(["default", "nonempty", "min", "nullable", "transform"]);

export const transform = {
  id: "route-search-optional",
  description:
    "Chuyển .catch('') trên Zod SearchSchema / validateSearch sang .optional().catch(undefined) khi chưa có .default()/.nullable()/.nonempty() để tránh tràn query param rỗng lên URL.",
  extensions: [".ts", ".tsx"],

  plan({ ts, filePath, relPath, sourceText }) {
    const cleanText = stripBom(sourceText);
    const kind = filePath.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    const delta = sourceText.length - cleanText.length;

    if ((sf.parseDiagnostics || []).length > 0) {
      return { edits: [], findings: [], skipped: [{ file: relPath, line: 1, reason: "parse_diagnostics" }] };
    }

    const edits = [];
    const findings = [];
    const skipped = [];
    const fileLooksLikeRouteSearch = /(?:^|[/_.-])search(?:[-_.]?(?:schema|params))?\.|\$search/i.test(relPath.replace(/\\/g, "/"));

    function walk(node) {
      if (
        ts.isCallExpression(node) &&
        ts.isPropertyAccessExpression(node.expression) &&
        node.expression.name.text === "catch" &&
        node.arguments.length === 1 &&
        ts.isStringLiteral(node.arguments[0]) &&
        node.arguments[0].text === ""
      ) {
        const loc = sf.getLineAndCharacterOfPosition(node.getStart(sf));
        const { rootIsZ, steps } = inspectZodChain(ts, node);
        const ownerLooksSearch = hasSearchOwnerInAncestors(ts, node);
        if (!rootIsZ) {
          skipped.push({ file: relPath, line: loc.line + 1, reason: "non_zod_catch_empty_string" });
        } else if (!fileLooksLikeRouteSearch && !ownerLooksSearch) {
          skipped.push({ file: relPath, line: loc.line + 1, reason: "not_search_schema_scope" });
        } else if (steps[0]?.name !== "string") {
          skipped.push({ file: relPath, line: loc.line + 1, reason: "non_z_string_root_chain" });
        } else if (steps.slice(0, -1).some((s) => DISALLOWED_PRIOR_METHODS.has(s.name))) {
          skipped.push({ file: relPath, line: loc.line + 1, reason: "preserves_non_optional_or_default_type" });
        } else {
          const propNode = node.expression.name;
          const dotStart = propNode.getStart(sf) - 1;
          const callEnd = node.getEnd();
          if (dotStart < 0 || cleanText[dotStart] !== ".") {
            skipped.push({ file: relPath, line: loc.line + 1, reason: "unexpected_dot_span" });
          } else if (hasCommentsInside(ts, cleanText, dotStart, callEnd)) {
            skipped.push({ file: relPath, line: loc.line + 1, reason: "comment_inside_catch_span" });
          } else {
            const alreadyOptional = steps.slice(0, -1).some((s) => s.name === "optional");
            const replacement = alreadyOptional ? ".catch(undefined)" : ".optional().catch(undefined)";
            edits.push({
              start: dotStart + delta,
              end: callEnd + delta,
              newText: replacement,
              line: loc.line + 1,
            });
            findings.push({
              file: relPath,
              line: loc.line + 1,
              before: cleanText.slice(dotStart, callEnd),
              after: replacement,
            });
          }
        }
      }
      ts.forEachChild(node, walk);
    }

    walk(sf);
    return { edits, findings, skipped };
  },

  verifySyntax({ ts, filePath, nextText }) {
    const cleanText = stripBom(nextText);
    const kind = filePath.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    return (sf.parseDiagnostics || []).length === 0;
  },
};
