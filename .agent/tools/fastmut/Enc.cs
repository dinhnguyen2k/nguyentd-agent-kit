using System;
using System.Collections.Generic;
using System.Collections.Immutable;
using System.IO;
using System.Linq;
using System.Reflection.Metadata;
using System.Reflection.PortableExecutable;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Emit;
using Microsoft.CodeAnalysis.Text;

namespace FastMut;

internal sealed record EncDelta(byte[] Md, byte[] Il, byte[] Pdb);

// Multi-generation Edit-and-Continue session (Gen 0 -> Gen 1 -> ... -> Gen N).
// Updates the live runner in-place across edits and target-file switches; TryDeltaFromGen0 feeds fresh runners.
internal sealed class EncSession : IDisposable
{
    private readonly ModuleMetadata _meta;
    private readonly PEReader _pe;
    private readonly CSharpCompilation _gen0Comp;
    private readonly EmitBaseline _gen0Baseline;
    private CSharpCompilation _prevComp;
    private EmitBaseline _baseline;
    public byte[] BaseDll { get; }

    private EncSession(CSharpCompilation g, EmitBaseline b, ModuleMetadata m, PEReader p, byte[] d) { _gen0Comp = _prevComp = g; _gen0Baseline = _baseline = b; _meta = m; _pe = p; BaseDll = d; }

    public static EncSession Create(CSharpCompilation gen0, byte[] dll)
    {
        var meta = ModuleMetadata.CreateFromImage(ImmutableArray.Create(dll));
        var pe = new PEReader(new MemoryStream(dll));
        var md = pe.GetMetadataReader();
        var baseline = EmitBaseline.CreateInitialBaseline(gen0, meta,
            _ => EditAndContinueMethodDebugInformation.Create(default, default),
            h => { var rva = md.GetMethodDefinition(h).RelativeVirtualAddress; return rva == 0 ? default : pe.GetMethodBody(rva).LocalSignature; },
            hasPortableDebugInformation: true);
        return new EncSession(gen0, baseline, meta, pe, dll);
    }

    public EncDelta TryNextDelta(CSharpCompilation cur, IReadOnlyList<string> paths, out string reason)
    {
        var d = EmitFrom(_prevComp, _baseline, cur, paths, out var next, out reason);
        if (d is not null && next is not null) { _prevComp = cur; _baseline = next; }
        return d;
    }

    public EncDelta TryDeltaFromGen0(CSharpCompilation cur, IReadOnlyList<string> paths, out string reason) =>
        EmitFrom(_gen0Comp, _gen0Baseline, cur, paths, out _, out reason);

    private static EncDelta EmitFrom(CSharpCompilation from, EmitBaseline baseLine, CSharpCompilation cur,
        IReadOnlyList<string> paths, out EmitBaseline next, out string reason)
    {
        next = null;
        var prevBy = from.SyntaxTrees.ToDictionary(t => t.FilePath, StringComparer.Ordinal);
        var curBy = cur.SyntaxTrees.ToDictionary(t => t.FilePath, StringComparer.Ordinal);
        var edits = new List<SemanticEdit>();
        var inserted = new HashSet<ISymbol>(SymbolEqualityComparer.Default);
        foreach (var p in paths.Distinct(StringComparer.Ordinal))
        {
            if (!prevBy.TryGetValue(p, out var ot) || !curBy.TryGetValue(p, out var nt))
            { reason = $"file list changed: {Path.GetFileName(p)}"; return null; }
            if (ot.ToString() == nt.ToString()) continue;
            if (!CollectFileEdits(ot, nt, from.GetSemanticModel(ot), cur.GetSemanticModel(nt), edits, inserted, out reason)) return null;
        }
        if (edits.Count == 0) { reason = null; return new EncDelta([], [], []); }
        using var md = new MemoryStream(); using var il = new MemoryStream(); using var pdb = new MemoryStream();
        var diff = cur.EmitDifference(baseLine, edits, inserted.Contains, md, il, pdb);
        if (!diff.Success)
        {
            reason = string.Join("; ", diff.Diagnostics.Where(d => d.Severity == DiagnosticSeverity.Error).Take(3).Select(d => d.ToString()));
            return null;
        }
        next = diff.Baseline; reason = null;
        return new EncDelta(md.ToArray(), il.ToArray(), pdb.ToArray());
    }

    private static bool CollectFileEdits(SyntaxTree ot, SyntaxTree nt, SemanticModel om, SemanticModel nm,
        List<SemanticEdit> edits, HashSet<ISymbol> inserted, out string reason)
    {
        reason = null;
        var oTypes = ot.GetRoot().DescendantNodes().OfType<TypeDeclarationSyntax>().ToList();
        var nTypes = nt.GetRoot().DescendantNodes().OfType<TypeDeclarationSyntax>().ToList();
        if (oTypes.Count != nTypes.Count) { reason = "type count changed"; return false; }
        for (var i = 0; i < oTypes.Count; i++)
        {
            var o = oTypes[i]; var n = nTypes[i];
            if (Header(ot, o) != Header(nt, n)) { reason = $"type header changed: {n.Identifier.ValueText}"; return false; }
            if (om.GetDeclaredSymbol(o) is not INamedTypeSymbol oSym || nm.GetDeclaredSymbol(n) is not INamedTypeSymbol nSym)
            { reason = $"unresolved type {n.Identifier.ValueText}"; return false; }
            var oMap = KeyedMembers(o.Members); var nMap = KeyedMembers(n.Members);
            if (oMap is null || nMap is null) { reason = $"duplicate member key in {n.Identifier.ValueText}"; return false; }
            if (oMap.Keys.Any(k => !nMap.ContainsKey(k))) { reason = $"member removed in {n.Identifier.ValueText}"; return false; }
            bool ctor = false, cctor = false;
            foreach (var (k, mem) in nMap)
            {
                if (!oMap.TryGetValue(k, out var oldMem))
                {
                    if (!CanInsert(mem)) { reason = $"unsupported insert: {k}"; return false; }
                    if (mem is FieldDeclarationSyntax nf)
                        foreach (var v in nf.Declaration.Variables)
                            if (nm.GetDeclaredSymbol(v) is { } fs) { edits.Add(new(SemanticEditKind.Insert, null, fs)); inserted.Add(fs); }
                    else if (nm.GetDeclaredSymbol(mem) is { } ns) { edits.Add(new(SemanticEditKind.Insert, null, ns)); inserted.Add(ns); }
                    continue;
                }
                if (oldMem.ToString() != mem.ToString() && !PairMember(om, nm, oSym, nSym, oldMem, mem, edits, ref ctor, ref cctor, out reason))
                    return false;
            }
        }
        return true;
    }

    private static string Header(SyntaxTree t, TypeDeclarationSyntax d) =>
        t.GetText().ToString(TextSpan.FromBounds(d.SpanStart, d.OpenBraceToken == default ? d.Span.End : d.OpenBraceToken.Span.End)).Trim();

    private static Dictionary<string, MemberDeclarationSyntax> KeyedMembers(SyntaxList<MemberDeclarationSyntax> list)
    {
        var map = new Dictionary<string, MemberDeclarationSyntax>(StringComparer.Ordinal);
        foreach (var m in list)
        {
            if (m is TypeDeclarationSyntax) continue;
            var k = MemberKey(m);
            if (k is null || !map.TryAdd(k, m)) return null;
        }
        return map;
    }

    private static string MemberKey(MemberDeclarationSyntax m) => m switch
    {
        MethodDeclarationSyntax md => $"M:{md.ExplicitInterfaceSpecifier}{md.Identifier.ValueText}`{md.TypeParameterList?.Parameters.Count ?? 0}({Sig(md.ParameterList)})",
        ConstructorDeclarationSyntax cd => $"C:{(cd.Modifiers.Any(SyntaxKind.StaticKeyword) ? "s" : "i")}({Sig(cd.ParameterList)})",
        DestructorDeclarationSyntax => "D:~",
        PropertyDeclarationSyntax pd => $"P:{pd.ExplicitInterfaceSpecifier}{pd.Identifier.ValueText}",
        IndexerDeclarationSyntax id => $"I:{id.ExplicitInterfaceSpecifier}this[{string.Join(",", id.ParameterList.Parameters.Select(p => $"{p.Modifiers}{p.Type}"))}]",
        OperatorDeclarationSyntax od => $"O:{od.OperatorToken.ValueText}({Sig(od.ParameterList)})",
        ConversionOperatorDeclarationSyntax co => $"V:{co.Type}({Sig(co.ParameterList)})",
        FieldDeclarationSyntax fd => $"F:{string.Join(",", fd.Declaration.Variables.Select(v => v.Identifier.ValueText))}",
        EventFieldDeclarationSyntax ef => $"E:{string.Join(",", ef.Declaration.Variables.Select(v => v.Identifier.ValueText))}",
        EventDeclarationSyntax ev => $"E:{ev.ExplicitInterfaceSpecifier}{ev.Identifier.ValueText}",
        _ => null
    };

    private static string Sig(ParameterListSyntax pl) => pl is null ? "" : string.Join(",", pl.Parameters.Select(p => $"{p.Modifiers}{p.Type}"));

    private static bool CanInsert(MemberDeclarationSyntax m) => m is MethodDeclarationSyntax or FieldDeclarationSyntax or PropertyDeclarationSyntax && !m.Modifiers.Any(k => k.IsKind(SyntaxKind.PublicKeyword) || k.IsKind(SyntaxKind.ProtectedKeyword) || k.IsKind(SyntaxKind.AbstractKeyword) || k.IsKind(SyntaxKind.VirtualKeyword) || k.IsKind(SyntaxKind.OverrideKeyword));
    private static bool PairMember(SemanticModel om, SemanticModel nm, INamedTypeSymbol oSym, INamedTypeSymbol nSym, MemberDeclarationSyntax o, MemberDeclarationSyntax n, List<SemanticEdit> edits, ref bool ctor, ref bool cctor, out string reason)
    {
        reason = null;
        if (n is BaseMethodDeclarationSyntax)
        {
            if (o.Modifiers.ToString() != n.Modifiers.ToString()) { reason = "method modifiers changed"; return false; }
            if (om.GetDeclaredSymbol(o) is not { } os || nm.GetDeclaredSymbol(n) is not { } ns) { reason = "unresolved method"; return false; }
            edits.Add(new(SemanticEditKind.Update, os, ns)); return true;
        }
        if (n is BasePropertyDeclarationSyntax np)
        {
            if (om.GetDeclaredSymbol(o) is not IPropertySymbol op || nm.GetDeclaredSymbol(np) is not IPropertySymbol nps)
            { reason = "unresolved property"; return false; }
            if (op.GetMethod is { } og && nps.GetMethod is { } ng) edits.Add(new(SemanticEditKind.Update, og, ng));
            if (op.SetMethod is { } os && nps.SetMethod is { } ns) edits.Add(new(SemanticEditKind.Update, os, ns));
            return np is not PropertyDeclarationSyntax { Initializer: not null } pd || AddCtors(oSym, nSym, pd.Modifiers.Any(SyntaxKind.StaticKeyword), edits, ref ctor, ref cctor, out reason);
        }
        if (n is FieldDeclarationSyntax nf)
        {
            if (nf.Modifiers.Any(SyntaxKind.ConstKeyword)) { reason = "const field changed"; return false; }
            return AddCtors(oSym, nSym, nf.Modifiers.Any(SyntaxKind.StaticKeyword), edits, ref ctor, ref cctor, out reason);
        }
        reason = $"{n.Kind()} changed"; return false;
    }

    private static bool AddCtors(INamedTypeSymbol oSym, INamedTypeSymbol nSym, bool isStatic, List<SemanticEdit> edits, ref bool ctor, ref bool cctor, out string reason)
    {
        reason = null; if (isStatic ? cctor : ctor) return true;
        var name = isStatic ? ".cctor" : ".ctor"; var oc = oSym.GetMembers(name); var nc = nSym.GetMembers(name);
        if (oc.Length != nc.Length) { reason = $"{name} count changed in {nSym.Name}"; return false; }
        for (var i = 0; i < oc.Length; i++) edits.Add(new(SemanticEditKind.Update, oc[i], nc[i]));
        if (isStatic) cctor = true; else ctor = true; return true;
    }

    public void Dispose() { _pe.Dispose(); _meta.Dispose(); }
}
