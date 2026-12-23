using System;
using System.Collections;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Diagnostics;
using Microsoft.CodeAnalysis.Emit;
using Microsoft.CodeAnalysis.Text;
using Microsoft.Extensions.Logging.Abstractions;
using Stryker.Abstractions;
using Stryker.Abstractions.Options;
using Stryker.Configuration.Options;
using Stryker.Core.Compiling;
using Stryker.Core.InjectedHelpers;
using Stryker.Core.Mutants;
using Stryker.Utilities.Logging;

namespace FastMut;

internal sealed record RunContext(TextWriter Out, TextWriter Err, CancellationToken Cancel, Dictionary<string, string> Env, ProjectSession Session);
internal sealed record Settings(int MaxWorkers, int FixtureTimeoutMs, string RunnerDll, bool Server, bool DbReset)
{
    public const string MutantFloorVar = "FASTMUT_MUTANT_TIMEOUT_FLOOR_MS";
    private static readonly string DefaultRunner = Path.Combine(Path.GetDirectoryName(Path.GetDirectoryName(Path.GetDirectoryName(AppContext.BaseDirectory.TrimEnd('/', '\\'))))!, "runner/bin/Release/net8.0/Runner.dll");
    public static Settings From(Dictionary<string, string> e) => new(
        Int(e, "FASTMUT_MAX_WORKERS", 1, 6), Int(e, "FASTMUT_FIXTURE_TIMEOUT_MS", 0, 180_000),
        e.GetValueOrDefault("FASTMUT_RUNNER_DLL") ?? DefaultRunner,
        e.GetValueOrDefault("FASTMUT_SERVER") != "0", e.GetValueOrDefault("FASTMUT_DB_RESET") != "0");
    private static int Int(Dictionary<string, string> e, string k, int min, int d) => e.TryGetValue(k, out var v) && int.TryParse(v, out var n) && n >= min ? n : d;
}

internal sealed class Runner(string dll, string deps, string rcfg) : IDisposable
{
    private Process _p;
    public int Pid => _p?.Id ?? 0;
    public string Sid { get; set; }

    public void Start()
    {
        var psi = new ProcessStartInfo("dotnet") { RedirectStandardInput = true, RedirectStandardOutput = true, UseShellExecute = false };
        foreach (var a in new[] { "exec", "--depsfile", deps, "--runtimeconfig", rcfg, dll }) psi.ArgumentList.Add(a);
        psi.Environment["DOTNET_CLI_TELEMETRY_OPTOUT"] = "1"; psi.Environment["DOTNET_MODIFIABLE_ASSEMBLIES"] = "debug";
        _p = Process.Start(psi)!;
    }

    public void Send(object req) { _p.StandardInput.WriteLine(JsonSerializer.Serialize(req)); _p.StandardInput.Flush(); }
    public JsonElement Call(object req, int timeoutMs, CancellationToken ct = default) { Send(req); return Read(timeoutMs, ct); }

    public JsonElement Read(int timeoutMs, CancellationToken ct)
    {
        var task = _p.StandardOutput.ReadLineAsync();
        using var delayCts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        if (Task.WhenAny(task, Task.Delay(timeoutMs, delayCts.Token)).GetAwaiter().GetResult() != task)
            throw ct.IsCancellationRequested ? new OperationCanceledException(ct) : new TimeoutException($"runner timed out after {timeoutMs} ms");
        delayCts.Cancel();
        var line = task.Result ?? throw new InvalidOperationException("runner exited");
        using var doc = JsonDocument.Parse(line);
        if (doc.RootElement.TryGetProperty("error", out var err)) throw new InvalidOperationException("runner: " + err.GetString());
        return doc.RootElement.Clone();
    }

    public bool TryAbort(int graceMs)
    {
        if (_p is null || _p.HasExited) return true;
        try
        {
            Send(new { op = "abort" });
            var end = DateTime.UtcNow.AddMilliseconds(graceMs);
            while (DateTime.UtcNow < end)
                if (Read(Math.Max(20, (int)(end - DateTime.UtcNow).TotalMilliseconds), CancellationToken.None).TryGetProperty("done", out _)) return true;
        }
        catch { }
        return false;
    }

    public void Dispose()
    {
        if (_p is null) return;
        var pid = _p.Id;
        try { _p.Kill(true); _p.WaitForExit(3000); } catch { }
        _p.Dispose(); _p = null;
        if (Sid is { } sid) { Program.CleanupSession(sid); File.Delete(Path.Combine(Program.SessionDir, pid + ".sid")); Sid = null; }
    }
}

internal sealed class ProjectSession : IDisposable
{
    public string MetaKey, MsbKey, BinStamp, ShadowDir, TestDll, SutDll, TestDeps, TestRcfg, RunnerDll, ActiveMutatedTarget, LastCoverRunSig;
    public string AsmName, TargetFileName, TestTarget, TestBin;
    public bool EncMode, DbReset;
    public List<string> CompileFiles = [], RefPaths = [], AnalyzerPaths = [];
    public List<ResourceDescription> Resources = [];
    public List<(string Logical, string Path)> ResourceFiles = [];
    public CSharpParseOptions Parse;
    public CSharpCompilationOptions Copts;
    public CSharpCompilation Gen0Comp;
    public EncSession Enc;
    public Runner Live;
    public List<(string Id, string Cls, string Name)> Cases = [];
    public Dictionary<string, JsonElement> LastResults;
    public readonly Dictionary<string, (long Len, long Ticks, string Text)> FileCache = new(StringComparer.Ordinal);
    public readonly HashSet<string> NonRerunnable = [];
    public void DropRunner() { Live?.Dispose(); Live = null; ActiveMutatedTarget = null; LastCoverRunSig = null; }
    public void DropEnc() { DropRunner(); Enc?.Dispose(); Enc = null; }
    public void Dispose() => DropEnc();
}

internal static class Program
{
    internal static readonly string Root = Environment.GetEnvironmentVariable("FASTMUT_ROOT") ?? "/tmp/fastmut";
    internal static string SessionDir => Path.Combine(Root, "tc-sessions");
    private static string CacheRoot => Path.Combine(Root, "cache");
    private static readonly JsonSerializerOptions CacheJson = new() { IncludeFields = true };
    private static readonly string[] PhaseOrder = ["meta", "parseAll", "generators", "base", "parseTarget", "mutate", "rollback", "emit", "encDelta", "shadow", "runnerStart", "discovery", "coverage", "mutants", "total"];

    private const string FastMutRuntimeCode = """
        namespace __FastMut {
            internal sealed class MutantContext : System.IDisposable {
                [System.ThreadStatic] private static int _d;
                public MutantContext() { _d++; } public void Dispose() { _d--; }
                public static bool InStatic() => _d > 0;
                public static T TrackValue<T>(System.Func<T> b) { using (new MutantContext()) return b(); }
            }
            public static class MutantControl {
                public static volatile bool CaptureCoverage; public static volatile int ActiveMutant = -1;
                private static readonly object _lock = new object();
                private static readonly System.Collections.Generic.HashSet<int> _cov = new(), _stat = new(), _mem = new();
                public static bool IsActive(int id) {
                    if (CaptureCoverage) { bool st = MutantContext.InStatic(); lock (_lock) { _cov.Add(id); if (st) _stat.Add(id); } return false; }
                    return id == ActiveMutant;
                }
                public static void HitMember(int m) { if (CaptureCoverage) { lock (_lock) _mem.Add(m); } }
                public static int[][] DrainCoverage() {
                    lock (_lock) {
                        var c = new int[_cov.Count]; _cov.CopyTo(c); _cov.Clear();
                        var s = new int[_stat.Count]; _stat.CopyTo(s); _stat.Clear();
                        var m = new int[_mem.Count]; _mem.CopyTo(m); _mem.Clear();
                        return new[] { c, s, m };
                    }
                }
            }
        }
        """;

    private sealed record Row(int Id, string Status, string Mutator, int Line, int Column, string Original, string Replacement);
    internal sealed record CoverTest(string Id, string Cls, double Ms, bool Touched, int[] Members, string Name);
    internal sealed record CoverCache(string ApiHash, List<CoverTest> Tests, double SetupMs = 0);
    private sealed class Item { public int Index, Id; public List<(string Id, double Ms)> Tests; public bool Static, OnServer; }
    private sealed class RunResult { public double Score, SetupMs; public string Mode; public Dictionary<string, int> Counts = []; public int RollbackRounds, Emits; public List<int> RolledBack = []; public Dictionary<string, double> Phases = []; public List<Row> Rows = []; public List<string> NonRerunnableTests = []; }

    internal static Dictionary<string, string> EnvVars() =>
        Environment.GetEnvironmentVariables().Cast<DictionaryEntry>().Where(e => ((string)e.Key).StartsWith("FASTMUT_", StringComparison.Ordinal)).ToDictionary(e => (string)e.Key, e => (string)e.Value);

    private static int Main(string[] args)
    {
        if (args is ["serve", var sock]) return Daemon.Serve(sock);
        if (args is ["stop", var sut, var test]) return Daemon.Stop(sut, test);
        if (!args.Contains("--no-daemon")) return Daemon.Run(args);
        using var ses = new ProjectSession();
        return Execute(args.Where(a => a != "--no-daemon").ToArray(), new RunContext(Console.Out, Console.Error, CancellationToken.None, EnvVars(), ses));
    }

    internal static List<string> Positionals(string[] args)
    {
        var pos = new List<string>();
        for (var i = 0; i < args.Length; i++)
            switch (args[i]) { case "--json": case "--repeat": case "--rollback": case "--source-override": case "--lines": case "--filter": i++; break; case "--full-coverage": case "--no-daemon": case "--isolate": case "--no-result-cache": break; default: pos.Add(args[i]); break; }
        return pos;
    }

    internal static int Execute(string[] args, RunContext ctx)
    {
        var pos = new List<string>(); string jsonOut = null, rbMode = "semantic", filter = "";
        bool fullCov = false, noRes = false, isolate = false; int repeat = 1;
        List<(int Lo, int Hi)> lines = null; var overrides = new Dictionary<string, string>(StringComparer.Ordinal);
        for (var i = 0; i < args.Length; i++)
            switch (args[i])
            {
                case "--json": jsonOut = args[++i]; break; case "--repeat": repeat = int.Parse(args[++i]); break;
                case "--rollback": rbMode = args[++i]; break; case "--filter": filter = args[++i]; break;
                case "--full-coverage": fullCov = true; break; case "--no-result-cache": noRes = true; break; case "--isolate": isolate = true; break;
                case "--lines": lines = args[++i].Split(',').Select(p => p.Split('-')).Select(x => (int.Parse(x[0]), int.Parse(x[^1]))).ToList(); break;
                case "--source-override": var sp = args[++i]; var eq = sp.IndexOf('='); overrides[Path.GetFullPath(sp[..eq])] = File.ReadAllText(sp[(eq + 1)..]); break;
                default: pos.Add(args[i]); break;
            }
        if (pos.Count != 3 || repeat < 1 || rbMode is not ("semantic" or "emit"))
        { ctx.Err.WriteLine("usage: fastmut <sut.csproj> <file> <tests.csproj> [--json out.json] [--repeat N] [--rollback semantic|emit] [--full-coverage] [--isolate] [--lines a-b,c-d] [--no-result-cache] [--source-override <abs.cs>=<replacement>]"); return 2; }
        var cfg = Settings.From(ctx.Env);
        if (ctx.Env.ContainsKey(Settings.MutantFloorVar)) ctx.Err.WriteLine($"[fastmut] warning: {Settings.MutantFloorVar} không còn tác dụng; budget không tính thời gian dựng fixture nên biến này bị bỏ qua");
        ApplicationLogging.LoggerFactory = NullLoggerFactory.Instance;
        var ses = ctx.Session ?? new ProjectSession();
        try
        {
            SweepSessions();
            var runs = new List<RunResult>();
            for (var i = 0; i < repeat; i++)
            {
                ctx.Cancel.ThrowIfCancellationRequested();
                var r = RunOnce(ses, Path.GetFullPath(pos[0]), pos[1].Replace('\\', '/'), Path.GetFullPath(pos[2]), rbMode, filter, cfg, fullCov, noRes, isolate, lines, overrides, ctx);
                runs.Add(r);
                int C(string s) => r.Counts.GetValueOrDefault(s);
                ctx.Out.WriteLine($"run {i + 1}: mutants={r.Rows.Count} killed={C("Killed")} timeout={C("Timeout")} survived={C("Survived")} nocoverage={C("NoCoverage")} compileError={C("CompileError")} rollbackRounds={r.RollbackRounds} emits={r.Emits} score={r.Score:F1}%");
            }
            foreach (var r in runs.Last().Rows.Where(r => r.Status is "Survived" or "NoCoverage").OrderBy(r => r.Line).ThenBy(r => r.Column))
                ctx.Out.WriteLine($"  {r.Status,-10} #{r.Id} L{r.Line}:{r.Column} {r.Mutator}: {r.Original} -> {r.Replacement}");
            ctx.Out.WriteLine($"{"phase",-12}" + string.Concat(runs.Select((_, i) => $"{"run" + (i + 1),10}")));
            foreach (var k in PhaseOrder) ctx.Out.WriteLine($"{k,-12}" + string.Concat(runs.Select(r => r.Phases.TryGetValue(k, out var v) ? $"{v,10:F1}" : $"{"-",10}")));
            if (jsonOut != null) File.WriteAllText(jsonOut, JsonSerializer.Serialize(new { rollbackMode = rbMode, repeat, runs = runs.Select(r => new { r.Score, r.Mode, r.SetupMs, r.Counts, r.RollbackRounds, r.Emits, r.RolledBack, r.Phases, r.Rows, r.NonRerunnableTests }) }, new JsonSerializerOptions { WriteIndented = true }));
            return 0;
        }
        catch (OperationCanceledException) { ctx.Err.WriteLine("[fastmut] hủy: client đã ngắt kết nối"); return 130; }
        catch (Exception ex) { ctx.Err.WriteLine($"fastmut failed: {ex.Message}"); return 1; }
        finally { if (ctx.Session is null) ses.Dispose(); }
    }

    private static RunResult RunOnce(ProjectSession ses, string sutProj, string fileArg, string testProj, string rbMode, string filter, Settings cfg,
        bool fullCov, bool noRes, bool isolate, List<(int Lo, int Hi)> lineFilter, Dictionary<string, string> overrides, RunContext ctx)
    {
        var totalSw = Stopwatch.StartNew(); var sw = Stopwatch.StartNew(); var ph = new Dictionary<string, double>();
        var stage = "meta";
        using var hb = new Timer(_ => { var s = Volatile.Read(ref stage); if (s != "mutants") ctx.Err.WriteLine($"[fastmut] đang xử lý pha {s} ({Dur(totalSw.Elapsed.TotalSeconds)})..."); }, null, 4000, 4000);
        var sutDir = Path.GetDirectoryName(sutProj)!;
        var msbKey = Hash($"{ProjStamp(sutProj)}|{ProjStamp(testProj)}");
        if (ses.MsbKey != msbKey) LoadMeta(ses, sutProj, sutDir, testProj, msbKey);
        if (!File.Exists(ses.TestTarget)) throw new InvalidOperationException($"Test project is not built: {ses.TestTarget}");
        var target = ResolveTarget(ses.CompileFiles, sutDir, fileArg);
        if (overrides.Keys.FirstOrDefault(k => !ses.CompileFiles.Contains(k)) is { } stray)
            throw new InvalidOperationException($"--source-override is not a compile item of the SUT: {stray}");
        ph["meta"] = Lap(sw);

        var diskTexts = ReadCached(ses, overrides);
        ph["parseAll"] = Lap(sw);
        var optsKey = Hash($"{ses.AsmName}|{string.Join(",", ses.Parse.PreprocessorSymbolNames)}|{ses.Parse.LanguageVersion}|{ses.Copts.NullableContextOptions}|{ses.Copts.AllowUnsafe}|{string.Join(";", ses.RefPaths.Select(Stamp))}|{string.Join(";", ses.AnalyzerPaths.Select(Stamp))}|{string.Join(";", ses.ResourceFiles.Select(r => r.Logical + "=" + Stamp(r.Path)))}|{string.Join(";", ses.CompileFiles.Select(Stamp))}|{filter}");
        if (ses.MetaKey != optsKey || ses.Gen0Comp is null)
        {
            Volatile.Write(ref stage, "base");
            ses.DropEnc(); ses.MetaKey = optsKey;
            LoadOrBuildBase(ses, diskTexts, ph, sw);
            ctx.Err.WriteLine($"[{totalSw.Elapsed.TotalSeconds,6:F2}s] base ready: {ses.CompileFiles.Count} sources, {ses.RefPaths.Count} refs, target {target}");
        }
        else { ph["generators"] = 0; ph["base"] = 0; }

        var shadow = Path.Combine(Root, "shadow", Key(sutProj + "|" + testProj));
        var binStamp = TopBinStamp(ses.TestBin);
        if (ses.BinStamp != binStamp || !Directory.Exists(shadow))
        {
            ses.DropRunner();
            if (Directory.Exists(shadow)) Directory.Delete(shadow, true);
            Directory.CreateDirectory(Path.GetDirectoryName(shadow)!);
            Exec("cp", "-al", ses.TestBin, shadow); ses.BinStamp = binStamp;
        }
        ses.ShadowDir = shadow;
        var tn = Path.GetFileNameWithoutExtension(ses.TestTarget);
        ses.TestDll = Path.Combine(shadow, Path.GetFileName(ses.TestTarget)); ses.SutDll = Path.Combine(shadow, ses.TargetFileName);
        ses.TestDeps = Path.Combine(shadow, tn + ".deps.json"); ses.TestRcfg = Path.Combine(shadow, tn + ".runtimeconfig.json");
        ses.RunnerDll = Path.Combine(shadow, "Runner.dll");
        var dbReset = cfg.DbReset && File.Exists(Path.Combine(shadow, "Testcontainers.PostgreSql.dll"));
        var targetText = diskTexts[target]; var parsed = Parse(targetText, target, ses.Parse);
        ph["parseTarget"] = Lap(sw);

        var apiHash = ApiFingerprint(parsed);
        var resFile = Path.Combine(CacheRoot, "result", Hash($"{optsKey}|{binStamp}|{cfg.Server}|{dbReset}|{isolate}|{rbMode}|{cfg.RunnerDll}|{target}|{targetText}|{filter}|{string.Join(",", lineFilter?.Select(x => $"{x.Lo}-{x.Hi}") ?? [])}") + ".json");
        if (!noRes && !fullCov && File.Exists(resFile))
        { ctx.Err.WriteLine("[fastmut] kết quả không đổi: dùng lại"); return JsonSerializer.Deserialize<RunResult>(File.ReadAllText(resFile), CacheJson)!; }

        var compBase = ses.Gen0Comp;
        foreach (var f in ses.CompileFiles)
            if (f != target && compBase.SyntaxTrees.FirstOrDefault(t => t.FilePath == f) is { } ot && ot.ToString() != diskTexts[f])
                compBase = compBase.ReplaceSyntaxTree(ot, Parse(diskTexts[f], f, ses.Parse));
        var origTree = compBase.SyntaxTrees.First(t => t.FilePath == target);
        var inj = new CodeInjection();
        var orch = new CsharpMutantOrchestrator(new MutantPlacer(inj), null, new StrykerOptions { OptimizationMode = OptimizationModes.CoverageBasedTest | OptimizationModes.CaptureCoveragePerTest, MutationLevel = MutationLevel.Standard });
        var rawMut = orch.Mutate(parsed, compBase.ReplaceSyntaxTree(origTree, parsed).GetSemanticModel(parsed));
        var mutants = orch.GetLatestMutantBatch().ToList();
        var lineKeep = lineFilter is null ? null : mutants.Where(m => InLines(m.Mutation.OriginalNode.GetLocation(), lineFilter)).Select(m => m.Id).ToHashSet();
        if (lineKeep is { Count: 0 }) { ph["mutate"] = Lap(sw); ph["total"] = totalSw.Elapsed.TotalMilliseconds; return new RunResult { Mode = "line-filter", Phases = ph }; }
        var probed = rawMut.WithRootAndOptions(new ProbeRewriter(inj.HelperNamespace).Visit(rawMut.GetRoot()), rawMut.Options);
        ph["mutate"] = Lap(sw);
        Volatile.Write(ref stage, "rollback");

        var content = new Content(compBase.ReplaceSyntaxTree(origTree, probed));
        var rb = new CSharpRollbackProcess(); int rbRounds = 0, emits = 0; double rbMs = 0, emitMs = 0; var rolledBack = new HashSet<int>();
        if (rbMode == "semantic")
            for (var a = 1; a < 50; a++)
            {
                var rsw = Stopwatch.StartNew();
                var diags = content.Comp.GetSemanticModel(content.SyntaxTrees.First(t => t.FilePath == target)).GetDiagnostics();
                var ids = diags.Any(d => d.Severity == DiagnosticSeverity.Error) ? rb.RollbackMutationsInError(content, diags, ModeFor(a), false) : null;
                rbMs += rsw.Elapsed.TotalMilliseconds; if (ids is null) break;
                foreach (var x in ids) rolledBack.Add(x); rbRounds++;
            }
        var gen0Changed = ses.Gen0Comp.SyntaxTrees.Where(t => diskTexts.TryGetValue(t.FilePath, out var dt) && (t.FilePath == target || t.ToString() != dt)).Select(t => t.FilePath).ToList();
        var changedPaths = ses.ActiveMutatedTarget is { } prev && !gen0Changed.Contains(prev) ? [.. gen0Changed, prev] : gen0Changed;
        sw.Restart(); EncDelta delta = null;
        if (rbMode == "semantic")
        {
            var canWarm = cfg.Server && !isolate && ses.Live is not null && ses.EncMode && ses.DbReset == dbReset;
            if (!canWarm) ses.DropEnc();
            ses.Enc ??= EncSession.Create(ses.Gen0Comp, File.ReadAllBytes(Path.Combine(CacheRoot, "base", ses.MetaKey, "base.dll")));
            delta = ses.Enc.TryNextDelta(content.Comp, changedPaths, out var reason);
            if (delta is null && ses.Live is not null) { ctx.Err.WriteLine($"[fastmut] enc fallback ({reason}); rebuild base"); ses.DropEnc(); }
        }
        MemoryStream fullMs = delta is null ? EmitWithRollback(content, rb, ses.Resources, ref rbRounds, ref emits, ref rbMs, ref emitMs, rolledBack) : null;
        ph["encDelta"] = delta is null ? 0 : Lap(sw); ph["rollback"] = rbMs; ph["emit"] = emitMs;

        var useServer = cfg.Server && !isolate && delta is not null;
        var warmHit = useServer && ses.Live is not null && ses.EncMode && ses.DbReset == dbReset;
        ctx.Err.WriteLine($"[fastmut] warm: hit={warmHit}");
        if (!warmHit)
        {
            ses.DropRunner();
            if (!File.Exists(ses.SutDll)) throw new InvalidOperationException($"{ses.TargetFileName} not found in {ses.TestBin}");
            File.Delete(ses.SutDll);
            if (delta is not null) File.WriteAllBytes(ses.SutDll, ses.Enc!.BaseDll); else using (var fs = File.Create(ses.SutDll)) fullMs!.WriteTo(fs);
            File.Copy(cfg.RunnerDll, ses.RunnerDll, true);
        }
        ph["shadow"] = Lap(sw);

        Volatile.Write(ref stage, "discovery");
        var rsw2 = Stopwatch.StartNew();
        var runner = warmHit ? ses.Live! : StartRunner(ses);
        ph["runnerStart"] = warmHit ? 0 : Lap(rsw2);
        var cases = warmHit ? ses.Cases : LoadRunner(runner, ses);
        if (!string.IsNullOrEmpty(filter)) { cases = cases.Where(c => $"{c.Cls}.{c.Name}".Contains(filter, StringComparison.OrdinalIgnoreCase)).ToList(); if (cases.Count == 0) throw new InvalidOperationException($"no tests matched --filter '{filter}'"); }
        ph["discovery"] = warmHit ? 0 : Lap(rsw2);
        if (delta is not null) { runner.Call(new { op = "apply", md = Convert.ToBase64String(delta.Md), il = Convert.ToBase64String(delta.Il), pdb = Convert.ToBase64String(delta.Pdb) }, 60_000, ctx.Cancel); ses.ActiveMutatedTarget = target; }
        if (useServer) { ses.Live = runner; ses.Cases = cases; ses.EncMode = true; ses.DbReset = dbReset; }

        Volatile.Write(ref stage, "coverage");
        var coverFile = Path.Combine(CacheRoot, "cover", Hash($"{optsKey}|{binStamp}|{target}|{dbReset}|{filter}") + ".json");
        var prior = !fullCov && File.Exists(coverFile) ? JsonSerializer.Deserialize<CoverCache>(File.ReadAllText(coverFile)) : null;
        var full = prior is null || prior.ApiHash != apiHash;
        var state = full ? new CoverCache(apiHash, cases.Select(c => new CoverTest(c.Id, c.Cls, 1, false, [], c.Name)).ToList()) : prior!;
        var covSig = Hash($"{target}|{targetText}|{apiHash}|{binStamp}|{dbReset}|{runner.Pid}");
        var toRun = !full && warmHit && ses.LastCoverRunSig == covSig && ses.LastResults is not null ? [] : state.Tests.Where(t => full || t.Touched).ToList();
        var results = toRun.Count == 0 && ses.LastResults is not null ? ses.LastResults : new Dictionary<string, JsonElement>();
        var setupMs = state.SetupMs; var resets = new List<double>();
        try
        {
            if (toRun.Count > 0)
            {
                var csw = Stopwatch.StartNew();
                var endMap = RunCopies(runner, toRun.Select((t, i) => (i, -1, t.Id, cfg.FixtureTimeoutMs)).ToList(), dbReset, false, true, cfg.FixtureTimeoutMs, resets, ctx.Cancel, out _, out _);
                for (var i = 0; i < toRun.Count; i++)
                {
                    var e = endMap[i];
                    results[toRun[i].Id] = JsonSerializer.SerializeToElement(new { id = toRun[i].Id, passed = !e.GetProperty("failed").GetBoolean(), failure = e.GetProperty("failure"), ms = e.GetProperty("ms"), covered = e.GetProperty("covered"), statics = e.GetProperty("statics"), members = e.GetProperty("members") });
                }
                setupMs = Math.Max(0, csw.Elapsed.TotalMilliseconds - results.Values.Sum(x => x.GetProperty("ms").GetDouble()));
                var bad = results.Values.Where(x => !x.GetProperty("passed").GetBoolean()).Select(x => x.GetProperty("failure").GetString() ?? x.GetProperty("id").GetString()).Take(3).ToList();
                if (bad.Count > 0) throw new InvalidOperationException($"baseline tests failed on mutated build (coverage run): {string.Join(", ", bad)}");
                state = state with { SetupMs = setupMs, Tests = state.Tests.Select(t => results.TryGetValue(t.Id, out var x) ? t with { Ms = x.GetProperty("ms").GetDouble(), Members = x.GetProperty("members").EnumerateArray().Select(v => v.GetInt32()).ToArray(), Touched = t.Touched || x.GetProperty("covered").GetArrayLength() > 0 || x.GetProperty("statics").GetArrayLength() > 0 || x.GetProperty("members").GetArrayLength() > 0 } : t).ToList() };
                Directory.CreateDirectory(Path.GetDirectoryName(coverFile)!); WriteAtomic(coverFile, JsonSerializer.SerializeToUtf8Bytes(state));
                ses.LastCoverRunSig = covSig; ses.LastResults = results;
            }
        }
        catch { if (ReferenceEquals(ses.Live, runner)) ses.DropRunner(); else runner.Dispose(); throw; }
        ph["coverage"] = Lap(sw);

        var tIndex = state.Tests.Select((t, i) => (t.Id, i)).ToDictionary(x => x.Id, x => x.i);
        var coveredBy = new Dictionary<int, List<int>>(); var staticIds = new HashSet<int>();
        foreach (var r in results.Values)
        {
            var ti = tIndex[r.GetProperty("id").GetString()!];
            foreach (var m in r.GetProperty("covered").EnumerateArray()) (coveredBy.TryGetValue(m.GetInt32(), out var l) ? l : coveredBy[m.GetInt32()] = []).Add(ti);
            foreach (var m in r.GetProperty("statics").EnumerateArray()) staticIds.Add(m.GetInt32());
        }
        var touchedTypes = warmHit ? mutants.Where(m => coveredBy.ContainsKey(m.Id)).Select(m => m.Mutation.OriginalNode.Ancestors().OfType<TypeDeclarationSyntax>().FirstOrDefault()).Where(t => t is not null).ToHashSet() : null;
        if (touchedTypes is { Count: > 0 })
            foreach (var m in mutants.Where(m => !coveredBy.ContainsKey(m.Id) && InStaticContext(m.Mutation.OriginalNode) && touchedTypes.Contains(m.Mutation.OriginalNode.Ancestors().OfType<TypeDeclarationSyntax>().FirstOrDefault())))
                coveredBy[m.Id] = Enumerable.Range(0, state.Tests.Count).ToList();
        foreach (var m in staticIds.Concat(mutants.Where(m => coveredBy.ContainsKey(m.Id) && InStaticContext(m.Mutation.OriginalNode)).Select(m => m.Id)))
            coveredBy[m] = Enumerable.Range(0, state.Tests.Count).ToList();

        var byStart = mutants.Select(o => (o.Id, o.Mutation.OriginalNode.Span.Start, o.Mutation.OriginalNode.Span.End)).OrderBy(x => x.Start).ToList();
        var starts = byStart.Select(x => x.Start).ToArray();
        var rowsArr = new Row[mutants.Count];
        Row RowOf(int i, string st) { var m = mutants[i]; var p = m.Mutation.OriginalNode.GetLocation().GetLineSpan().StartLinePosition; return new Row(m.Id, st, m.Mutation.Type.ToString(), p.Line + 1, p.Character + 1, m.Mutation.OriginalNode.ToString().Trim(), m.Mutation.ReplacementNode?.ToString().Trim() ?? ""); }
        var queue = new List<Item>();
        for (var i = 0; i < mutants.Count; i++)
        {
            var m = mutants[i]; if (lineKeep is not null && !lineKeep.Contains(m.Id)) continue;
            var sp = m.Mutation.OriginalNode.Span;
            if (m.Mutation.Type.ToString() == "Block" && HasInnerMutant(byStart, starts, m.Id, sp.Start, sp.End)) rowsArr[i] = RowOf(i, "Ignored");
            else if (rolledBack.Contains(m.Id)) rowsArr[i] = RowOf(i, "CompileError");
            else if (!coveredBy.TryGetValue(m.Id, out var cov) || cov.Count == 0) rowsArr[i] = RowOf(i, "NoCoverage");
            else
            {
                var isStatic = staticIds.Contains(m.Id) || InStaticContext(m.Mutation.OriginalNode);
                var ordered = cov.OrderBy(j => state.Tests[j].Ms).Select(j => (state.Tests[j].Id, state.Tests[j].Ms)).ToList();
                queue.Add(new Item { Index = i, Id = m.Id, Tests = ordered, Static = isStatic, OnServer = useServer && !isStatic && !ordered.Any(x => ses.NonRerunnable.Contains(x.Id)) });
            }
        }
        queue = queue.OrderBy(q => q.Tests[0].Ms).ThenBy(q => q.Id).ToList();
        var serverItems = queue.Where(q => q.OnServer).ToList(); var isoItems = queue.Where(q => !q.OnServer).ToList();
        var mode = serverItems.Count > 0 ? "server" : "per-mutant";
        ctx.Err.WriteLine($"[fastmut] mode={mode} setupMs={setupMs:F0}; server {serverItems.Count} mutants, per-mutant {isoItems.Count}");
        if (cfg.MaxWorkers == 1 && queue.Count > 1) ctx.Err.WriteLine($"[fastmut] warning: FASTMUT_MAX_WORKERS=1, {queue.Count} mutants will run strictly one after another");
        ctx.Err.WriteLine($"[fastmut] workers={Math.Max(serverItems.Count > 0 ? 1 : 0, Math.Clamp((isoItems.Count + 7) / 8, 1, cfg.MaxWorkers))} (max {cfg.MaxWorkers})");

        Volatile.Write(ref stage, "mutants");
        int queued = queue.Count, resolved = 0; double lastShown = -4.0; var progGate = new object(); var mutSw = Stopwatch.StartNew();
        void Resolve(Item it, string st)
        {
            if (rowsArr[it.Index] is not null) return;
            rowsArr[it.Index] = RowOf(it.Index, st);
            var done = Interlocked.Increment(ref resolved); var el = mutSw.Elapsed.TotalSeconds;
            lock (progGate) { if (done < queued && el - lastShown < 4.0) return; lastShown = el; }
            ctx.Err.WriteLine($"[fastmut] tiến độ {done}/{queued} mutant ({100.0 * done / queued:F0}%), đã chạy {Dur(el)}, ETA {Dur(el / done * (queued - done))}");
        }

        EncDelta isoDelta = null;
        EncDelta GetIsoDelta() => delta is null ? null : isoDelta ??= ses.Enc.TryDeltaFromGen0(content.Comp, gen0Changed, out _) ?? delta;
        var remaining = new List<Item>(serverItems);
        while (remaining.Count > 0)
        {
            ctx.Cancel.ThrowIfCancellationRequested();
            var copies = remaining.SelectMany(it => it.Tests.Select(x => (It: it, Uid: x.Id, Budget: 5000 + (int)(2 * x.Ms)))).ToList();
            var left = remaining.ToDictionary(it => it.Id, it => it.Tests.Count);
            var suspect = new HashSet<int>();
            var active = ses.Live ?? StartAndApply(ses, GetIsoDelta());
            try
            {
                RunCopies(active, copies.Select((x, i) => (i, x.It.Id, x.Uid, x.Budget)).ToList(), dbReset, false, false, cfg.FixtureTimeoutMs, resets, ctx.Cancel, out var timedOut, out var _, ev =>
                {
                    var idx = ev.GetProperty("c").GetInt32(); var it = copies[idx].It;
                    if (ev.GetProperty("confirmed").GetBoolean()) { Resolve(it, "Killed"); left[it.Id] = 0; }
                    else if (ev.GetProperty("suspect").GetBoolean()) { suspect.Add(it.Id); ses.NonRerunnable.Add(copies[idx].Uid); }
                    else if (--left[it.Id] == 0 && !suspect.Contains(it.Id)) Resolve(it, "Survived");
                });
                if (timedOut >= 0) { Resolve(copies[timedOut].It, "Timeout"); ses.DropRunner(); remaining = remaining.Where(x => rowsArr[x.Index] is null).ToList(); }
                else { isoItems.AddRange(remaining.Where(x => rowsArr[x.Index] is null)); remaining.Clear(); }
            }
            catch (OperationCanceledException) { ses.DropRunner(); throw; }
            catch (Exception ex) when (ex is IOException or InvalidOperationException)
            { ctx.Err.WriteLine($"[fastmut] server failed; mutants without a row run per-runner: {ex.Message}"); ses.DropRunner(); isoItems.AddRange(remaining.Where(x => rowsArr[x.Index] is null)); remaining.Clear(); }
        }
        if (!useServer) runner.Dispose();

        if (isoItems.Count > 0)
        {
            // Precompute Gen0 delta on main thread before Parallel.For (EmitDifference is not thread-safe!).
            var preIsoDelta = GetIsoDelta();
            var iq = new ConcurrentQueue<Item>(isoItems); var errs = new ConcurrentQueue<Exception>();
            Parallel.For(0, Math.Clamp((isoItems.Count + 7) / 8, 1, cfg.MaxWorkers), workerId =>
            {
                Runner wr = null;
                try
                {
                    while (iq.TryDequeue(out var it))
                    {
                        ctx.Cancel.ThrowIfCancellationRequested();
                        var fresh = it.Static || wr is null;
                        if (fresh) { wr?.Dispose(); wr = StartAndApply(ses, preIsoDelta); }
                        var copies = it.Tests.Select((x, i) => (i, it.Id, x.Id, 5000 + (int)(2 * x.Ms))).ToList();
                        try
                        {
                            // Only trust a failure without sentinel when the runner is genuinely fresh (or dbReset is on).
                            var ends = RunCopies(wr, copies, dbReset, fresh, false, cfg.FixtureTimeoutMs, resets, ctx.Cancel, out var timedOut, out var _, ev => { });
                            var confirmed = ends.Values.Any(e => e.GetProperty("confirmed").GetBoolean());
                            var suspect = ends.Values.Any(e => e.GetProperty("suspect").GetBoolean());
                            if (timedOut >= 0) { Resolve(it, "Timeout"); wr.Dispose(); wr = null; }
                            else if (confirmed) Resolve(it, "Killed");
                            else if (suspect) { wr.Dispose(); wr = StartAndApply(ses, preIsoDelta); var re = RunCopies(wr, copies, dbReset, true, false, cfg.FixtureTimeoutMs, resets, ctx.Cancel, out var t2, out var k2); Resolve(it, t2 >= 0 ? "Timeout" : k2 ? "Killed" : re.Count == copies.Count ? "Survived" : "InfraError"); }
                            else Resolve(it, ends.Count == copies.Count ? "Survived" : "InfraError");
                        }
                        catch (OperationCanceledException) { wr?.Dispose(); wr = null; throw; }
                        catch { Resolve(it, "InfraError"); wr?.Dispose(); wr = null; }
                    }
                }
                catch (Exception e) { errs.Enqueue(e); }
                finally { wr?.Dispose(); }
            });
            ctx.Cancel.ThrowIfCancellationRequested();
            if (errs.TryDequeue(out var f)) throw new InvalidOperationException("mutant worker failed", f);
        }
        ph["mutants"] = Lap(sw); ph["total"] = totalSw.Elapsed.TotalMilliseconds;
        if (resets.Count > 0) { var sr = resets.OrderBy(x => x).ToArray(); ctx.Err.WriteLine($"[fastmut] reset: n={sr.Length} avg={sr.Average():F0} ms p95={sr[(int)(sr.Length * 0.95)]:F0} ms"); }
        var rows = rowsArr.Where(r => r is not null).ToList();
        var counts = rows.GroupBy(r => r.Status).ToDictionary(g => g.Key, g => g.Count());
        var kc = counts.GetValueOrDefault("Killed") + counts.GetValueOrDefault("Timeout");
        var denom = kc + counts.GetValueOrDefault("Survived") + counts.GetValueOrDefault("NoCoverage");
        var resObj = new RunResult { Score = denom == 0 ? 0 : 100.0 * kc / denom, Counts = counts, RollbackRounds = rbRounds, Emits = emits, RolledBack = rolledBack.OrderBy(i => i).ToList(), Phases = ph, Rows = rows, NonRerunnableTests = ses.NonRerunnable.ToList(), Mode = mode, SetupMs = setupMs };
        if (!noRes && rows.All(r => r.Status is not ("Timeout" or "InfraError"))) { Directory.CreateDirectory(Path.GetDirectoryName(resFile)!); WriteAtomic(resFile, JsonSerializer.SerializeToUtf8Bytes(resObj, CacheJson)); }
        return resObj;
    }

    private static Dictionary<int, JsonElement> RunCopies(Runner r, List<(int C, int M, string T, int Budget)> copies, bool reset, bool isolate, bool capture,
        int fixTimeout, List<double> resets, CancellationToken ct, out int timedOut, out bool anyKilled, Action<JsonElement> onEnd = null)
    {
        timedOut = -1; anyKilled = false; var ends = new Dictionary<int, JsonElement>(); var armed = -1;
        r.Send(new { op = "run", reset, isolate, capture, copies = copies.Select(x => new { c = x.C, m = x.M, t = x.T }) });
        while (true)
        {
            JsonElement ev;
            try { ev = r.Read(armed >= 0 ? copies[armed].Budget : fixTimeout, ct); }
            catch (OperationCanceledException) { r.TryAbort(600); throw; }
            catch (TimeoutException) { timedOut = armed; return ends; }
            if (ev.TryGetProperty("done", out _)) return ends;
            var k = ev.GetProperty("ev").GetString();
            if (k == "start") armed = ev.GetProperty("c").GetInt32();
            else if (k == "reset") lock (resets) resets.Add(ev.GetProperty("ms").GetDouble());
            else if (k == "end")
            {
                armed = -1; ends[ev.GetProperty("c").GetInt32()] = ev;
                if (ev.GetProperty("failed").GetBoolean()) anyKilled = true;
                onEnd?.Invoke(ev);
            }
        }
    }

    private static void LoadMeta(ProjectSession ses, string sutProj, string sutDir, string testProj, string msbKey)
    {
        var se = Msb(sutProj, "-getProperty:AssemblyName", "-getProperty:TargetFileName", "-getProperty:DefineConstants", "-getProperty:Nullable", "-getProperty:AllowUnsafeBlocks", "-getProperty:IntermediateOutputPath", "-getProperty:LangVersion", "-getProperty:TargetFramework", "-getItem:Compile", "-getItem:EmbeddedResource");
        var p = se.RootElement.GetProperty("Properties");
        var inter = Path.Combine(sutDir, p.GetProperty("IntermediateOutputPath").GetString()!.Replace('\\', '/'));
        if (!Directory.Exists(inter)) throw new InvalidOperationException($"generated sources dir missing: {inter}");
        var files = se.RootElement.GetProperty("Items").GetProperty("Compile").EnumerateArray().Select(e => FullPath(sutDir, e)).ToList();
        files.AddRange(Directory.GetFiles(inter, "*.cs").Where(f => !files.Contains(f)));
        var res = new List<ResourceDescription>(); var resF = new List<(string, string)>();
        if (se.RootElement.GetProperty("Items").TryGetProperty("EmbeddedResource", out var emb))
            foreach (var e in emb.EnumerateArray())
            { var fp = FullPath(sutDir, e); var nm = e.TryGetProperty("LogicalName", out var l) ? l.GetString()! : throw new InvalidOperationException($"EmbeddedResource without LogicalName: {fp}"); res.Add(new(nm, () => File.OpenRead(fp), true)); resF.Add((nm, fp)); }
        var obj = Path.Combine(Root, "meta", Key(sutProj), "obj"); CopyAssets(Path.Combine(sutDir, "obj"), obj);
        var ri = Msb(sutProj, "-t:ResolveReferences", "-p:BuildProjectReferences=false", "-p:BaseIntermediateOutputPath=" + obj + "/", "-p:MSBuildProjectExtensionsPath=" + obj + "/", "-getItem:ReferencePath", "-getItem:Analyzer").RootElement.GetProperty("Items");
        var tp = Msb(testProj, "-getProperty:TargetPath", "-getProperty:TargetFileName").RootElement.GetProperty("Properties").GetProperty("TargetPath").GetString()!;
        ses.AsmName = p.GetProperty("AssemblyName").GetString()!; ses.TargetFileName = p.GetProperty("TargetFileName").GetString()!;
        ses.CompileFiles = files; ses.Resources = res; ses.ResourceFiles = resF;
        ses.RefPaths = ri.GetProperty("ReferencePath").EnumerateArray().Select(e => FullPath(sutDir, e)).Where(x => x.EndsWith(".dll", StringComparison.OrdinalIgnoreCase)).ToList();
        ses.AnalyzerPaths = ri.GetProperty("Analyzer").EnumerateArray().Select(e => FullPath(sutDir, e)).ToList();
        ses.TestTarget = tp; ses.TestBin = Path.GetDirectoryName(tp)!;
        ses.Parse = CSharpParseOptions.Default.WithLanguageVersion(ResolveLang(p.GetProperty("LangVersion").GetString(), p.GetProperty("TargetFramework").GetString()!)).WithPreprocessorSymbols((p.GetProperty("DefineConstants").GetString() ?? "").Split(';', StringSplitOptions.RemoveEmptyEntries));
        ses.Copts = new(OutputKind.DynamicallyLinkedLibrary, allowUnsafe: p.GetProperty("AllowUnsafeBlocks").GetString() == "true", nullableContextOptions: p.GetProperty("Nullable").GetString() switch { "enable" => NullableContextOptions.Enable, "annotations" => NullableContextOptions.Annotations, "warnings" => NullableContextOptions.Warnings, _ => NullableContextOptions.Disable }, deterministic: true);
        ses.MsbKey = msbKey;
    }

    private static Dictionary<string, string> ReadCached(ProjectSession ses, Dictionary<string, string> overrides)
    {
        var outMap = new Dictionary<string, string>(ses.CompileFiles.Count, StringComparer.Ordinal);
        foreach (var f in ses.CompileFiles)
        {
            if (overrides.TryGetValue(f, out var ov)) { outMap[f] = ov; continue; }
            var fi = new FileInfo(f);
            if (!ses.FileCache.TryGetValue(f, out var c) || c.Len != fi.Length || c.Ticks != fi.LastWriteTimeUtc.Ticks)
                ses.FileCache[f] = c = (fi.Length, fi.LastWriteTimeUtc.Ticks, File.ReadAllText(f));
            outMap[f] = c.Text;
        }
        return outMap;
    }

    private static Runner StartRunner(ProjectSession ses) { var r = new Runner(ses.RunnerDll, ses.TestDeps, ses.TestRcfg); r.Start(); return r; }
    private static Runner StartAndApply(ProjectSession ses, EncDelta d) { var r = StartRunner(ses); LoadRunner(r, ses); if (d is not null) r.Call(new { op = "apply", md = Convert.ToBase64String(d.Md), il = Convert.ToBase64String(d.Il), pdb = Convert.ToBase64String(d.Pdb) }, 60_000); return r; }
    private static List<(string Id, string Cls, string Name)> LoadRunner(Runner r, ProjectSession ses)
    {
        var res = r.Call(new { op = "load", test = ses.TestDll, sut = ses.SutDll }, 180_000);
        if (res.TryGetProperty("sid", out var s) && s.ValueKind == JsonValueKind.String)
        { r.Sid = s.GetString(); Directory.CreateDirectory(SessionDir); File.WriteAllText(Path.Combine(SessionDir, r.Pid + ".sid"), r.Sid); }
        return res.GetProperty("cases").EnumerateArray().Select(c => (c.GetProperty("id").GetString()!, c.GetProperty("cls").GetString()!, c.GetProperty("name").GetString()!)).ToList();
    }

    private static void LoadOrBuildBase(ProjectSession ses, Dictionary<string, string> diskTexts, Dictionary<string, double> ph, Stopwatch sw)
    {
        var dir = Path.Combine(CacheRoot, "base", ses.MetaKey); var dll = Path.Combine(dir, "base.dll"); var src = Path.Combine(dir, "sources.bin");
        var refs = ses.RefPaths.Select(p => (MetadataReference)MetadataReference.CreateFromFile(p)).ToList();
        if (File.Exists(dll) && File.Exists(src))
        {
            using var br = new BinaryReader(File.OpenRead(src), Encoding.UTF8); var n = br.ReadInt32(); var trees = new List<SyntaxTree>(n);
            for (var i = 0; i < n; i++) { var p = br.ReadString(); trees.Add(Parse(br.ReadString(), p, ses.Parse)); }
            ses.Gen0Comp = CSharpCompilation.Create(ses.AsmName, trees, refs, ses.Copts); ph["generators"] = 0; ph["base"] = Lap(sw); return;
        }
        var gens = ses.AnalyzerPaths.SelectMany(a => new AnalyzerFileReference(a, new AnalyzerLoader()).GetGenerators(LanguageNames.CSharp)).ToList();
        var inTrees = ses.CompileFiles.AsParallel().AsOrdered().Select(f => Parse(diskTexts[f], f, ses.Parse)).ToList();
        inTrees.Add(Parse(FastMutRuntimeCode, "__FastMut.g.cs", ses.Parse));
        CSharpGeneratorDriver.Create(gens, null, ses.Parse, null).RunGeneratorsAndUpdateCompilation(CSharpCompilation.Create(ses.AsmName, inTrees, refs, ses.Copts), out var g, out _);
        ses.Gen0Comp = (CSharpCompilation)g; ph["generators"] = Lap(sw);
        using var ms = new MemoryStream(); using var pdb = new MemoryStream();
        var res = ses.Gen0Comp.Emit(ms, pdbStream: pdb, manifestResources: ses.Resources, options: new EmitOptions(debugInformationFormat: DebugInformationFormat.PortablePdb));
        if (!res.Success) throw new InvalidOperationException("base emit failed: " + string.Join("; ", res.Diagnostics.Where(d => d.Severity == DiagnosticSeverity.Error).Take(3)));
        Directory.CreateDirectory(dir); WriteAtomic(dll, ms.ToArray());
        var tmp = src + ".tmp";
        using (var bw = new BinaryWriter(File.Create(tmp), Encoding.UTF8))
        { var l = ses.Gen0Comp.SyntaxTrees.ToList(); bw.Write(l.Count); foreach (var t in l) { bw.Write(t.FilePath); bw.Write(t.ToString()); } }
        File.Move(tmp, src, true); ph["base"] = Lap(sw);
    }

    // Rewrites Stryker helper namespace to baked-in __FastMut + injects HitMember(m) while preserving SyntaxAnnotations.
    private sealed class ProbeRewriter(string helperNs) : CSharpSyntaxRewriter
    {
        private int _next;
        private StatementSyntax Probe() => SyntaxFactory.ParseStatement($"__FastMut.MutantControl.HitMember({_next++}); ");
        private BlockSyntax Wrap(ArrowExpressionClauseSyntax a, bool isVoid) =>
            SyntaxFactory.Block(Probe(), a.Expression is ThrowExpressionSyntax te ? SyntaxFactory.ThrowStatement(te.Expression) : isVoid ? SyntaxFactory.ExpressionStatement(a.Expression) : SyntaxFactory.ReturnStatement(a.Expression));
        private static bool VoidLike(MethodDeclarationSyntax m) => m.ReturnType.ToString().Trim() is var rt && (rt == "void" || (m.Modifiers.Any(SyntaxKind.AsyncKeyword) && rt is "Task" or "ValueTask" or "System.Threading.Tasks.Task" or "System.Threading.Tasks.ValueTask"));
        public override SyntaxNode VisitIdentifierName(IdentifierNameSyntax n) => n.Identifier.ValueText == helperNs ? n.CopyAnnotationsTo(SyntaxFactory.IdentifierName("__FastMut").WithTriviaFrom(n)) : base.VisitIdentifierName(n);
        public override SyntaxNode VisitMethodDeclaration(MethodDeclarationSyntax n) { n = (MethodDeclarationSyntax)base.VisitMethodDeclaration(n)!; return n.Body is not null ? n.WithBody(n.Body.WithStatements(n.Body.Statements.Insert(0, Probe()))) : n.ExpressionBody is not null && !n.Modifiers.Any(SyntaxKind.ExternKeyword) ? n.WithBody(Wrap(n.ExpressionBody, VoidLike(n))).WithExpressionBody(null).WithSemicolonToken(default) : n; }
        public override SyntaxNode VisitConstructorDeclaration(ConstructorDeclarationSyntax n) { n = (ConstructorDeclarationSyntax)base.VisitConstructorDeclaration(n)!; return n.Body is not null ? n.WithBody(n.Body.WithStatements(n.Body.Statements.Insert(0, Probe()))) : n.ExpressionBody is not null ? n.WithBody(Wrap(n.ExpressionBody, true)).WithExpressionBody(null).WithSemicolonToken(default) : n; }
        public override SyntaxNode VisitAccessorDeclaration(AccessorDeclarationSyntax n) { n = (AccessorDeclarationSyntax)base.VisitAccessorDeclaration(n)!; return n.Body is not null ? n.WithBody(n.Body.WithStatements(n.Body.Statements.Insert(0, Probe()))) : n.ExpressionBody is not null ? n.WithBody(Wrap(n.ExpressionBody, !n.IsKind(SyntaxKind.GetAccessorDeclaration))).WithExpressionBody(null).WithSemicolonToken(default) : n; }
        public override SyntaxNode VisitPropertyDeclaration(PropertyDeclarationSyntax n) { n = (PropertyDeclarationSyntax)base.VisitPropertyDeclaration(n)!; return n.ExpressionBody is null ? n : n.WithExpressionBody(null).WithSemicolonToken(default).WithAccessorList(SyntaxFactory.AccessorList(SyntaxFactory.SingletonList(SyntaxFactory.AccessorDeclaration(SyntaxKind.GetAccessorDeclaration, Wrap(n.ExpressionBody, false))))); }
        public override SyntaxNode VisitOperatorDeclaration(OperatorDeclarationSyntax n) { n = (OperatorDeclarationSyntax)base.VisitOperatorDeclaration(n)!; return n.Body is not null ? n.WithBody(n.Body.WithStatements(n.Body.Statements.Insert(0, Probe()))) : n.ExpressionBody is not null ? n.WithBody(Wrap(n.ExpressionBody, false)).WithExpressionBody(null).WithSemicolonToken(default) : n; }
    }

    private static string ApiFingerprint(SyntaxTree tree) => Hash(string.Join("\n", tree.GetRoot().DescendantNodes().Select(n => n switch
    {
        TypeDeclarationSyntax d => $"T|{d.Modifiers}|{d.Kind()}|{d.Identifier}|{d.TypeParameterList}|{d.BaseList}|{d.ConstraintClauses}",
        EnumDeclarationSyntax e => $"E|{e.Modifiers}|{e.Identifier}|{e.BaseList}", AttributeSyntax a => $"A|{a}",
        FieldDeclarationSyntax f when f.Modifiers.Any(SyntaxKind.ConstKeyword) => $"K|{f}",
        MethodDeclarationSyntax m when !m.Modifiers.Any(SyntaxKind.PrivateKeyword) => $"M|{m.Modifiers}|{m.ReturnType}|{m.Identifier}|{m.TypeParameterList}|{m.ParameterList}",
        PropertyDeclarationSyntax p when !p.Modifiers.Any(SyntaxKind.PrivateKeyword) => $"P|{p.Modifiers}|{p.Type}|{p.Identifier}",
        _ => null
    }).Where(s => s is not null).OrderBy(s => s, StringComparer.Ordinal)));

    private static MemoryStream EmitWithRollback(Content content, CSharpRollbackProcess rb, List<ResourceDescription> res,
        ref int rounds, ref int emits, ref double rbMs, ref double emitMs, HashSet<int> rolledBack)
    {
        var ms = new MemoryStream();
        for (var a = 1; ; a++)
        {
            ms.SetLength(0); var esw = Stopwatch.StartNew(); var e = content.Comp.Emit(ms, manifestResources: res); emitMs += esw.Elapsed.TotalMilliseconds; emits++;
            if (e.Success) return ms;
            if (a >= 50) throw new InvalidOperationException("mutated assembly does not compile after 50 rollbacks");
            var rsw = Stopwatch.StartNew();
            var ids = rb.RollbackMutationsInError(content, e.Diagnostics, ModeFor(a), false) ?? throw new InvalidOperationException("compile error without mutation to roll back: " + string.Join("; ", e.Diagnostics.Where(d => d.Severity == DiagnosticSeverity.Error).Take(3)));
            rbMs += rsw.Elapsed.TotalMilliseconds; foreach (var x in ids) rolledBack.Add(x); rounds++;
        }
    }

    private static bool InStaticContext(SyntaxNode n) { for (; n is not null and not TypeDeclarationSyntax; n = n.Parent) if ((n is FieldDeclarationSyntax f && f.Modifiers.Any(SyntaxKind.StaticKeyword)) || (n is ConstructorDeclarationSyntax c && c.Modifiers.Any(SyntaxKind.StaticKeyword))) return true; return false; }
    private static bool HasInnerMutant(List<(int Id, int Start, int End)> bs, int[] starts, int id, int s, int e) { int lo = 0, hi = starts.Length; while (lo < hi) { var m = (lo + hi) / 2; if (starts[m] < s) lo = m + 1; else hi = m; } for (var j = lo; j < bs.Count && bs[j].Start < e; j++) if (bs[j].Id != id && bs[j].End <= e) return true; return false; }
    private static bool InLines(Location l, List<(int Lo, int Hi)> f) { var sp = l.GetLineSpan(); return f.Any(r => sp.StartLinePosition.Line + 1 <= r.Hi && r.Lo <= sp.EndLinePosition.Line + 1); }
    private static ICSharpRollbackProcess.Mode ModeFor(int a) => a == 49 ? ICSharpRollbackProcess.Mode.LastChance : a >= 47 ? ICSharpRollbackProcess.Mode.Aggressive : ICSharpRollbackProcess.Mode.Normal;
    private static SyntaxTree Parse(string t, string p, CSharpParseOptions o) => CSharpSyntaxTree.ParseText(SourceText.From(t, Encoding.UTF8), o, p);
    private static double Lap(Stopwatch sw) { var ms = sw.Elapsed.TotalMilliseconds; sw.Restart(); return ms; }
    private static string Dur(double s) => s < 60 ? $"{s:F0}s" : $"{(int)(s / 60)}m{(int)(s % 60):D2}s";
    private static string Hash(string s) => Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(s)))[..24];
    internal static string Key(string s) => Convert.ToHexString(SHA1.HashData(Encoding.UTF8.GetBytes(s)))[..12] + "-" + Path.GetFileNameWithoutExtension(s);
    private static string Stamp(string p) { var f = new FileInfo(p); return $"{f.FullName}|{f.Length}|{f.LastWriteTimeUtc.Ticks}"; }
    private static string ProjStamp(string p) { var a = Path.Combine(Path.GetDirectoryName(p)!, "obj", "project.assets.json"); return Stamp(p) + "|" + (File.Exists(a) ? Stamp(a) : ""); }
    private static string TopBinStamp(string bin) => Hash(string.Join("\n", Directory.EnumerateFiles(bin, "*.dll", SearchOption.TopDirectoryOnly).Order(StringComparer.Ordinal).Select(f => Path.GetFileName(f) + "|" + Stamp(f))));
    private static void WriteAtomic(string p, byte[] b) { var t = $"{p}.{Environment.ProcessId}.tmp"; File.WriteAllBytes(t, b); File.Move(t, p, true); }
    private static string FullPath(string dir, JsonElement e) => e.TryGetProperty("FullPath", out var fp) ? fp.GetString()! : Path.GetFullPath(Path.Combine(dir, e.GetProperty("Identity").GetString()!));
    private static string ResolveTarget(List<string> files, string dir, string arg) { var abs = Path.GetFullPath(Path.Combine(dir, arg)); if (files.Contains(abs)) return abs; var suf = "/" + arg.TrimStart('*', '/').Replace("**/", ""); var hits = files.Where(f => f.Replace('\\', '/').EndsWith(suf, StringComparison.Ordinal)).ToList(); return hits.Count == 1 ? hits[0] : throw new InvalidOperationException($"'{arg}' matches {hits.Count} compile items"); }
    private static void CopyAssets(string src, string dst) { Directory.CreateDirectory(dst); foreach (var f in Directory.GetFiles(src)) if (f.EndsWith(".json", StringComparison.Ordinal) || f.EndsWith(".props", StringComparison.Ordinal) || f.EndsWith(".targets", StringComparison.Ordinal)) File.Copy(f, Path.Combine(dst, Path.GetFileName(f)), true); }
    private static LanguageVersion ResolveLang(string v, string tfm) => !string.IsNullOrEmpty(v) && LanguageVersionFacts.TryParse(v, out var lv) ? lv : tfm switch { "net8.0" => LanguageVersion.CSharp12, "net9.0" => LanguageVersion.CSharp13, "net10.0" => LanguageVersion.CSharp14, _ => LanguageVersion.Default };
    private static void SweepSessions() { if (!Directory.Exists(SessionDir)) return; foreach (var f in Directory.GetFiles(SessionDir, "*.sid")) if (!Directory.Exists("/proc/" + Path.GetFileNameWithoutExtension(f))) { CleanupSession(File.ReadAllText(f)); File.Delete(f); } }
    internal static void CleanupSession(string sid) { foreach (var id in Capture("docker", "ps", "-aq", "--filter", "label=org.testcontainers.session-id=" + sid).Split('\n', StringSplitOptions.RemoveEmptyEntries)) Capture("docker", "rm", "-fv", id); }
    private static string Capture(params string[] argv) { var psi = new ProcessStartInfo(argv[0]) { RedirectStandardOutput = true, UseShellExecute = false }; foreach (var a in argv.Skip(1)) psi.ArgumentList.Add(a); using var p = Process.Start(psi)!; var o = p.StandardOutput.ReadToEnd(); p.WaitForExit(); return o; }
    private static void Exec(params string[] argv) { var psi = new ProcessStartInfo(argv[0]) { RedirectStandardError = true, UseShellExecute = false }; foreach (var a in argv.Skip(1)) psi.ArgumentList.Add(a); using var p = Process.Start(psi)!; var e = p.StandardError.ReadToEnd(); p.WaitForExit(); if (p.ExitCode != 0) throw new InvalidOperationException($"{argv[0]} failed: {e}"); }

    private static JsonDocument Msb(string proj, params string[] extra)
    {
        var full = Path.GetFullPath(proj); var dir = Path.GetDirectoryName(full)!;
        var sb = new StringBuilder(full).Append('|').AppendJoin(' ', extra).Append('|').Append(ProjStamp(full));
        for (var d = dir; d != null; d = Path.GetDirectoryName(d))
            foreach (var n in new[] { "Directory.Build.props", "Directory.Build.targets" })
                if (File.Exists(Path.Combine(d, n))) sb.Append('|').Append(Stamp(Path.Combine(d, n)));
        foreach (var f in Directory.EnumerateFiles(dir, "*", SearchOption.AllDirectories).Order())
        { var rel = Path.GetRelativePath(dir, f); if (!rel.StartsWith("bin/") && !rel.StartsWith("obj/") && !rel.StartsWith(".") && (f.EndsWith(".cs") || f.EndsWith("proj") || f.EndsWith(".props") || f.EndsWith(".targets"))) sb.Append('|').Append(rel); }
        var cf = Path.Combine(CacheRoot, "msb-" + Hash(sb.ToString()) + ".json");
        if (File.Exists(cf)) return JsonDocument.Parse(File.ReadAllText(cf));
        var psi = new ProcessStartInfo("dotnet") { RedirectStandardOutput = true, RedirectStandardError = true, UseShellExecute = false };
        psi.ArgumentList.Add("msbuild"); psi.ArgumentList.Add(proj); psi.ArgumentList.Add("-nologo"); foreach (var a in extra) psi.ArgumentList.Add(a);
        psi.Environment["MSBUILDDISABLENODEREUSE"] = "1"; psi.Environment["DOTNET_CLI_TELEMETRY_OPTOUT"] = "1";
        using var p = Process.Start(psi)!; var o = p.StandardOutput.ReadToEnd(); var e = p.StandardError.ReadToEnd(); p.WaitForExit();
        if (p.ExitCode != 0) throw new InvalidOperationException($"msbuild {proj} failed: {e}");
        Directory.CreateDirectory(CacheRoot); File.WriteAllText(cf, o); return JsonDocument.Parse(o);
    }

    private sealed class AnalyzerLoader : IAnalyzerAssemblyLoader { public void AddDependencyLocation(string f) { } public Assembly LoadFromPath(string f) => Assembly.LoadFrom(f); }
    private sealed class Content(CSharpCompilation c) : ICompilationContent { public CSharpCompilation Comp { get; private set; } = c; public IEnumerable<SyntaxTree> SyntaxTrees => Comp.SyntaxTrees; public void ReplaceSyntaxTree(SyntaxTree o, SyntaxTree u) => Comp = Comp.ReplaceSyntaxTree(o, u); }
}
