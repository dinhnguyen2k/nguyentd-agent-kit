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

const BUILTIN_GLOBAL_IDENTIFIERS = new Set([
  "Array",
  "Boolean",
  "Button",
  "Date",
  "Document",
  "Error",
  "Event",
  "Exclude",
  "Extract",
  "File",
  "Form",
  "Function",
  "Headers",
  "History",
  "Image",
  "Input",
  "JSON",
  "JSX",
  "Link",
  "Location",
  "Map",
  "Math",
  "Navigator",
  "Number",
  "Object",
  "Omit",
  "Option",
  "Partial",
  "Pick",
  "Promise",
  "Proxy",
  "React",
  "Record",
  "RegExp",
  "Request",
  "Response",
  "Select",
  "Set",
  "String",
  "Symbol",
  "Table",
  "Text",
  "URL",
  "Window",
]);

function collectDeclaredAndReferencedNames(ts, sf) {
  const declared = new Set();
  const referenced = new Set();
  function walk(node) {
    if (ts.isIdentifier(node)) {
      const p = node.parent;
      const isDecl =
        p &&
        ((ts.isVariableDeclaration(p) && p.name === node) ||
          (ts.isBindingElement(p) && p.name === node) ||
          (ts.isFunctionDeclaration(p) && p.name === node) ||
          (ts.isParameter(p) && p.name === node) ||
          (ts.isImportSpecifier(p) && p.name === node) ||
          (ts.isImportClause(p) && p.name === node) ||
          (ts.isNamespaceImport(p) && p.name === node) ||
          (ts.isClassDeclaration(p) && p.name === node) ||
          (ts.isInterfaceDeclaration(p) && p.name === node) ||
          (ts.isTypeAliasDeclaration(p) && p.name === node) ||
          (ts.isEnumDeclaration(p) && p.name === node) ||
          (ts.isTypeParameterDeclaration(p) && p.name === node) ||
          (ts.isModuleDeclaration(p) && p.name === node) ||
          (ts.isCatchClause(p) && p.variableDeclaration?.name === node));
      if (isDecl) {
        declared.add(node.text);
      } else if (
        p &&
        !((ts.isPropertyAccessExpression(p) && p.name === node) ||
          (ts.isPropertyAssignment(p) && p.name === node) ||
          (ts.isShorthandPropertyAssignment(p) && p.objectAssignmentInitializer === undefined && false) ||
          (ts.isPropertySignature(p) && p.name === node) ||
          (ts.isMethodDeclaration(p) && p.name === node) ||
          (ts.isMethodSignature(p) && p.name === node) ||
          (ts.isQualifiedName(p) && p.right === node) ||
          (ts.isJsxAttribute(p) && p.name === node))
      ) {
        referenced.add(node.text);
      }
    }
    ts.forEachChild(node, walk);
  }
  walk(sf);
  return { declared, referenced };
}

export const transform = {
  id: "lucide-named-import",
  description:
    "Chuyển import * as Icons from 'lucide-react' sang named import khi 100% usage là Icons.IconName tĩnh và không trùng tên trong scope.",
  extensions: [".ts", ".tsx", ".js", ".jsx"],

  plan({ ts, filePath, relPath, sourceText }) {
    const cleanText = stripBom(sourceText);
    const kind = filePath.endsWith(".tsx")
      ? ts.ScriptKind.TSX
      : filePath.endsWith(".jsx")
        ? ts.ScriptKind.JSX
        : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    const delta = sourceText.length - cleanText.length;

    if ((sf.parseDiagnostics || []).length > 0) {
      return { edits: [], findings: [], skipped: [{ file: relPath, line: 1, reason: "parse_diagnostics" }] };
    }

    const edits = [];
    const findings = [];
    const skipped = [];
    const { declared: declaredNames, referenced: referencedNames } = collectDeclaredAndReferencedNames(ts, sf);

    for (const stmt of sf.statements) {
      if (!ts.isImportDeclaration(stmt)) continue;
      if (!ts.isStringLiteral(stmt.moduleSpecifier) || stmt.moduleSpecifier.text !== "lucide-react") continue;
      const clause = stmt.importClause;
      if (!clause || clause.isTypeOnly || !clause.namedBindings || !ts.isNamespaceImport(clause.namedBindings)) continue;

      const nsName = clause.namedBindings.name.text;
      const loc = sf.getLineAndCharacterOfPosition(stmt.getStart(sf));
      if (hasCommentsInside(ts, cleanText, stmt.getStart(sf), stmt.getEnd())) {
        skipped.push({ file: relPath, line: loc.line + 1, reason: "comment_inside_import_declaration" });
        continue;
      }

      const usages = [];
      let unsafeReason = null;

      function scanUsages(node) {
        if (unsafeReason) return;
        if (ts.isIdentifier(node) && node.text === nsName) {
          const p = node.parent;
          if (p === clause.namedBindings) {
            /* declaration itself */
          } else if (ts.isPropertyAccessExpression(p) && p.expression === node) {
            usages.push({ node: p, icon: p.name.text });
          } else if (
            (ts.isVariableDeclaration(p) && p.name === node) ||
            (ts.isParameter(p) && p.name === node) ||
            (ts.isPropertyAssignment(p) && p.name === node)
          ) {
            unsafeReason = `shadowed_binding_${nsName}`;
          } else {
            unsafeReason = `dynamic_or_bare_namespace_usage_${nsName}`;
          }
        }
        ts.forEachChild(node, scanUsages);
      }
      scanUsages(sf);

      if (unsafeReason) {
        skipped.push({ file: relPath, line: loc.line + 1, reason: unsafeReason });
        continue;
      }
      if (usages.length === 0) {
        skipped.push({ file: relPath, line: loc.line + 1, reason: "unused_namespace_import" });
        continue;
      }

      const iconNames = [...new Set(usages.map((u) => u.icon))].sort();
      const collision = iconNames.find(
        (name) => declaredNames.has(name) || referencedNames.has(name) || BUILTIN_GLOBAL_IDENTIFIERS.has(name),
      );
      if (collision) {
        skipped.push({ file: relPath, line: loc.line + 1, reason: `identifier_collision_or_shadowing:${collision}` });
        continue;
      }

      for (const u of usages) {
        const uStart = u.node.getStart(sf);
        const uEnd = u.node.getEnd();
        if (hasCommentsInside(ts, cleanText, uStart, uEnd)) {
          unsafeReason = "comment_inside_icon_member_access";
          break;
        }
      }
      if (unsafeReason) {
        skipped.push({ file: relPath, line: loc.line + 1, reason: unsafeReason });
        continue;
      }

      const quote = cleanText[stmt.moduleSpecifier.getStart(sf)] === '"' ? '"' : "'";
      const hasSemi = cleanText.slice(stmt.getStart(sf), stmt.getEnd()).trimEnd().endsWith(";");
      const newImport = `import { ${iconNames.join(", ")} } from ${quote}lucide-react${quote}${hasSemi ? ";" : ""}`;
      edits.push({
        start: stmt.getStart(sf) + delta,
        end: stmt.getEnd() + delta,
        newText: newImport,
        line: loc.line + 1,
      });
      for (const u of usages) {
        edits.push({
          start: u.node.getStart(sf) + delta,
          end: u.node.getEnd() + delta,
          newText: u.icon,
          line: sf.getLineAndCharacterOfPosition(u.node.getStart(sf)).line + 1,
        });
      }
      findings.push({
        file: relPath,
        line: loc.line + 1,
        before: cleanText.slice(stmt.getStart(sf), stmt.getEnd()),
        after: newImport,
        icons: iconNames,
      });
    }

    return { edits, findings, skipped };
  },

  verifySyntax({ ts, filePath, nextText }) {
    const cleanText = stripBom(nextText);
    const kind = filePath.endsWith(".tsx")
      ? ts.ScriptKind.TSX
      : filePath.endsWith(".jsx")
        ? ts.ScriptKind.JSX
        : ts.ScriptKind.TS;
    const sf = ts.createSourceFile(filePath, cleanText, ts.ScriptTarget.Latest, true, kind);
    return (sf.parseDiagnostics || []).length === 0;
  },
};
