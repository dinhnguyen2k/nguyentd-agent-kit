function stripBom(text) {
  return text.startsWith("\uFEFF") ? text.slice(1) : text;
}

function hasCommentsInside(ts, sourceText, start, end) {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, false, ts.LanguageVariant.TSX, sourceText.slice(start, end));
  let tok = scanner.scan();
  while (tok !== ts.SyntaxKind.EndOfFileToken) {
    if (tok === ts.SyntaxKind.SingleLineCommentTrivia || tok === ts.SyntaxKind.MultiLineCommentTrivia) {
      return true;
    }
    tok = scanner.scan();
  }
  return false;
}

const STRING_MUTATOR_OR_CONSTRAINT = new Set([
  "trim",
  "toLowerCase",
  "toUpperCase",
  "min",
  "max",
  "length",
  "regex",
  "startsWith",
  "endsWith",
]);

function inspectZodChain(ts, expr) {
  const steps = [];
  let cur = expr;
  while (ts.isCallExpression(cur) && ts.isPropertyAccessExpression(cur.expression)) {
    steps.unshift({ name: cur.expression.name.text, call: cur });
    cur = cur.expression.expression;
  }
  const rootIsZ = ts.isIdentifier(cur) && cur.text === "z";
  return { rootIsZ, steps };
}

export const transform = {
  id: "zod-guid",
  description:
    "Chuyển z.string().uuid(...) sang z.guid(...) khi root AST là z và không có string mutator/constraint phía trước.",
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

    function walk(node) {
      if (
        ts.isCallExpression(node) &&
        ts.isPropertyAccessExpression(node.expression) &&
        node.expression.name.text === "uuid"
      ) {
        const loc = sf.getLineAndCharacterOfPosition(node.getStart(sf));
        const { rootIsZ, steps } = inspectZodChain(ts, node);
        if (!rootIsZ) {
          skipped.push({ file: relPath, line: loc.line + 1, reason: "non_zod_uuid_receiver" });
        } else {
          // Chỉ chấp nhận chuỗi trực tiếp z.string().uuid(...) không có step trung gian trước string() hoặc trước uuid()
          const uuidIdx = steps.length - 1;
          const prev = uuidIdx > 0 ? steps[uuidIdx - 1] : null;
          const hasStringMutatorBefore = steps
            .slice(0, uuidIdx)
            .some((s) => STRING_MUTATOR_OR_CONSTRAINT.has(s.name));

          if (hasStringMutatorBefore || uuidIdx !== 1 || !prev || prev.name !== "string" || prev.call.arguments.length > 0) {
            skipped.push({
              file: relPath,
              line: loc.line + 1,
              reason: hasStringMutatorBefore ? "pre_uuid_string_constraint_or_mutator" : "non_plain_z_string_uuid",
            });
          } else {
            const zCallStart = node.getStart(sf);
            const zCallEnd = node.getEnd();
            if (cleanText.slice(zCallStart, zCallStart + 2) !== "z.") {
              skipped.push({ file: relPath, line: loc.line + 1, reason: "unexpected_z_prefix_span" });
            } else if (hasCommentsInside(ts, cleanText, zCallStart, zCallEnd)) {
              skipped.push({ file: relPath, line: loc.line + 1, reason: "comment_inside_uuid_span" });
            } else {
              const argsText = node.arguments.map((a) => a.getText(sf)).join(", ");
              const replacement = `z.guid(${argsText})`;
              const original = cleanText.slice(zCallStart, zCallEnd);
              edits.push({ start: zCallStart + delta, end: zCallEnd + delta, newText: replacement, line: loc.line + 1 });
              findings.push({ file: relPath, line: loc.line + 1, before: original, after: replacement });
            }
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
