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

function getPropName(ts, prop) {
  if (!ts.isPropertyAssignment(prop) && !ts.isShorthandPropertyAssignment(prop)) return null;
  if (ts.isIdentifier(prop.name) || ts.isStringLiteral(prop.name)) return prop.name.text;
  return null;
}

function computePropertyDeleteSpan(text, list, propIndex) {
  const prop = list.properties[propIndex];
  let start = prop.getFullStart();
  let end = prop.getEnd();

  // Nếu có dấu phẩy đứng sau property này, xóa luôn cả dấu phẩy đó
  if (propIndex < list.properties.length - 1) {
    const after = text.slice(end);
    const commaMatch = after.match(/^[ \t]*,/);
    if (commaMatch) end += commaMatch[0].length;
  } else if (propIndex > 0) {
    // Property cuối cùng: xóa dấu phẩy trailing của property liền trước nếu nằm sau cùng
    const after = text.slice(end);
    const trailingComma = after.match(/^[ \t]*,/);
    if (trailingComma) {
      end += trailingComma[0].length;
    } else {
      const prevEnd = list.properties[propIndex - 1].getEnd();
      const between = text.slice(prevEnd, start);
      const commaIdx = between.indexOf(",");
      if (commaIdx >= 0) {
        start = prevEnd + commaIdx;
      }
    }
  }
  return { start, end };
}

export const transform = {
  id: "apply-sortkey-mapping",
  description:
    "Gỡ meta.sortKey trên ColumnDef chỉ có id (không có accessorKey/accessorFn/spread) theo mapping đã duyệt hoặc trên cột thuần id.",
  extensions: [".ts", ".tsx"],

  plan({ ts, filePath, relPath, sourceText, mappingEntry }) {
    const cleanText = stripBom(sourceText);
    const kind = filePath.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    const delta = sourceText.length - cleanText.length;

    if ((sf.parseDiagnostics || []).length > 0) {
      return { edits: [], findings: [], skipped: [{ file: relPath, line: 1, reason: "parse_diagnostics" }] };
    }

    const allowedColIds = mappingEntry && Array.isArray(mappingEntry.columnIds) ? new Set(mappingEntry.columnIds) : null;
    const edits = [];
    const findings = [];
    const skipped = [];

    function walk(node) {
      if (ts.isObjectLiteralExpression(node)) {
        let idValue = null;
        let hasAccessor = false;
        let hasSpreadOrComputed = false;
        let metaObj = null;

        for (const prop of node.properties) {
          if (ts.isSpreadAssignment(prop) || (ts.isPropertyAssignment(prop) && ts.isComputedPropertyName(prop.name))) {
            hasSpreadOrComputed = true;
            continue;
          }
          const name = getPropName(ts, prop);
          if (!name) continue;
          if (name === "id" && ts.isPropertyAssignment(prop) && ts.isStringLiteral(prop.initializer)) {
            idValue = prop.initializer.text;
          } else if (name === "accessorKey" || name === "accessorFn") {
            hasAccessor = true;
          } else if (name === "meta" && ts.isPropertyAssignment(prop) && ts.isObjectLiteralExpression(prop.initializer)) {
            metaObj = prop.initializer;
          }
        }

        if (idValue && metaObj) {
          const loc = sf.getLineAndCharacterOfPosition(metaObj.getStart(sf));
          const metaHasSpreadOrComputed = metaObj.properties.some(
            (p) => ts.isSpreadAssignment(p) || (ts.isPropertyAssignment(p) && ts.isComputedPropertyName(p.name)),
          );
          const sortKeyIdx = metaObj.properties.findIndex((p) => getPropName(ts, p) === "sortKey");

          if (sortKeyIdx >= 0) {
            if (hasAccessor) {
              skipped.push({ file: relPath, line: loc.line + 1, columnId: idValue, reason: "column_has_accessor" });
            } else if (hasSpreadOrComputed || metaHasSpreadOrComputed) {
              skipped.push({
                file: relPath,
                line: loc.line + 1,
                columnId: idValue,
                reason: "ambiguous_spread_or_computed_property",
              });
            } else if (allowedColIds && !allowedColIds.has(idValue)) {
              skipped.push({ file: relPath, line: loc.line + 1, columnId: idValue, reason: "not_in_approved_columnIds" });
            } else {
              const span = computePropertyDeleteSpan(cleanText, metaObj, sortKeyIdx);
              if (hasCommentsInside(ts, cleanText, span.start, span.end)) {
                skipped.push({
                  file: relPath,
                  line: loc.line + 1,
                  columnId: idValue,
                  reason: "comment_inside_sortKey_span",
                });
              } else {
                edits.push({
                  start: span.start + delta,
                  end: span.end + delta,
                  newText: "",
                  line: loc.line + 1,
                });
                findings.push({
                  file: relPath,
                  line: loc.line + 1,
                  columnId: idValue,
                  removed: cleanText.slice(span.start, span.end).trim(),
                });
              }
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
