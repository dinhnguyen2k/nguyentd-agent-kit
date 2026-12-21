using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Reflection.Metadata;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using Xunit;
using Xunit.Abstractions;
using Xunit.Sdk;

// Minimal live xUnit v2 host: 3 opcodes (load, apply, run).
// Direct IXunitTestCase.RunAsync with lazy fixture cache + in-process Npgsql replica-mode dirty-table reset.
internal static class Program
{
    private static readonly TextWriter Out = new StreamWriter(Console.OpenStandardOutput()) { AutoFlush = true };
    private static readonly object OutLock = new();
    private static Assembly _testAsm, _sutAsm;
    private static FieldInfo _capture, _active;
    private static MethodInfo _drain;
    private static Dictionary<string, ITestCase> _byId = [];
    private static readonly Dictionary<string, Dictionary<Type, object>> ColFix = [], ClsFix = [];
    private static readonly Dictionary<string, object[]> CtorCache = [];
    private static readonly HashSet<string> NonRerunnable = [];
    private static string _sid;
    private static volatile bool _abort;

    private static void Main()
    {
        Console.SetOut(Console.Error);
        var q = new BlockingCollection<string>();
        new Thread(() =>
        {
            using var r = new StreamReader(Console.OpenStandardInput());
            while (r.ReadLine() is { } l) { if (l.Contains("\"op\":\"abort\"", StringComparison.Ordinal)) _abort = true; else q.Add(l); }
            Environment.Exit(0);
        }) { IsBackground = true }.Start();
        foreach (var line in q.GetConsumingEnumerable())
        {
            object resp;
            try { using var doc = JsonDocument.Parse(line); resp = Dispatch(doc.RootElement); }
            catch (Exception ex) { resp = new { error = ex.ToString() }; }
            Emit(resp);
        }
    }

    private static void Emit(object ev) { lock (OutLock) { Out.WriteLine(JsonSerializer.Serialize(ev)); Out.Flush(); } }
    private static object Dispatch(JsonElement req) => req.GetProperty("op").GetString() switch { "load" => Load(req), "apply" => Apply(req), "run" => RunJob(req), _ => throw new InvalidOperationException("unknown op") };

    private static object Load(JsonElement req)
    {
        _testAsm = LoadExact(req.GetProperty("test").GetString()!);
        if (_testAsm.GetReferencedAssemblies().FirstOrDefault(n => n.Name == "Testcontainers") is { } tc)
            System.Runtime.Loader.AssemblyLoadContext.GetLoadContext(_testAsm)!.LoadFromAssemblyName(tc);
        _sutAsm = LoadExact(req.GetProperty("sut").GetString()!);
        var ctrl = _sutAsm.GetType("__FastMut.MutantControl", true)!;
        _capture = ctrl.GetField("CaptureCoverage")!; _active = ctrl.GetField("ActiveMutant")!; _drain = ctrl.GetMethod("DrainCoverage")!;
        var fw = new XunitTestFramework(SilentSink.Instance);
        var sink = new DiscoverySink();
        fw.GetDiscoverer(new ReflectionAssemblyInfo(_testAsm)).Find(false, sink, new Options());
        sink.Wait();
        _byId = sink.Cases.ToDictionary(c => c.UniqueID);
        return new { ok = true, sid = TcSession(), cases = sink.Cases.Select(c => new { id = c.UniqueID, cls = c.TestMethod.TestClass.Class.Name, name = c.DisplayName }).ToList() };
    }

    private static object Apply(JsonElement req)
    {
        var md = Convert.FromBase64String(req.GetProperty("md").GetString()!);
        if (md.Length > 0) MetadataUpdater.ApplyUpdate(_sutAsm, md, Convert.FromBase64String(req.GetProperty("il").GetString()!), Convert.FromBase64String(req.GetProperty("pdb").GetString()!));
        return new { ok = true };
    }

    private static object RunJob(JsonElement req)
    {
        _abort = false;
        bool capture = req.TryGetProperty("capture", out var cap) && cap.GetBoolean();
        bool isolate = req.TryGetProperty("isolate", out var iso) && iso.GetBoolean();
        bool reset = req.TryGetProperty("reset", out var rst) && rst.GetBoolean();
        var killed = new HashSet<int>();
        var sync = SynchronizationContext.Current;
        try
        {
            SynchronizationContext.SetSynchronizationContext(null);
            foreach (var cp in req.GetProperty("copies").EnumerateArray())
            {
                if (_abort) break;
                int c = cp.GetProperty("c").GetInt32(), m = cp.GetProperty("m").GetInt32();
                var uid = cp.GetProperty("t").GetString()!;
                if (m >= 0 && killed.Contains(m)) continue;
                var tc = (IXunitTestCase)_byId[uid];
                var ctor = GetCtorArgsAsync(tc).GetAwaiter().GetResult();
                if (reset && DbResetter.ResetOrInitAsync(AllFixtures()).GetAwaiter().GetResult() is >= 0 and var rms) Emit(new { ev = "reset", ms = rms });
                _active.SetValue(null, m); _capture.SetValue(null, capture);
                if (capture) _drain.Invoke(null, null);
                Emit(new { ev = "start", c, sid = TcSession() });
                var bus = new CopyBus(); var sw = Stopwatch.StartNew();
                RunCaseAsync(tc, ctor, bus).GetAwaiter().GetResult();
                var ms = sw.Elapsed.TotalMilliseconds;
                _active.SetValue(null, -1); _capture.SetValue(null, false);
                var data = capture ? (int[][])_drain.Invoke(null, null)! : null;
                bool confirmed = false, suspect = false;
                if (bus.Failed && m >= 0)
                {
                    if (isolate || reset) confirmed = true;
                    else if (NonRerunnable.Contains(uid)) suspect = true;
                    else
                    {
                        var sent = new CopyBus(); RunCaseAsync(tc, ctor, sent).GetAwaiter().GetResult();
                        if (!sent.Failed) confirmed = true; else { suspect = true; NonRerunnable.Add(uid); }
                    }
                    if (confirmed) killed.Add(m);
                }
                Emit(new { ev = "end", c, m, failed = bus.Failed, confirmed, suspect, failure = bus.Failure, ms, covered = data?[0], statics = data?[1], members = data?[2] });
            }
        }
        finally { _active.SetValue(null, -1); _capture.SetValue(null, false); SynchronizationContext.SetSynchronizationContext(sync); }
        return new { ok = true, done = true, sid = TcSession() };
    }

    private static async Task RunCaseAsync(IXunitTestCase tc, object[] ctor, CopyBus bus) { try { await tc.RunAsync(SilentSink.Instance, bus, ctor, new ExceptionAggregator(), new CancellationTokenSource()); } catch (Exception e) { bus.Fail(e.ToString()); } }
    private static async Task<object[]> GetCtorArgsAsync(IXunitTestCase tc)
    {
        var cls = tc.TestMethod.TestClass.Class.Name; if (CtorCache.TryGetValue(cls, out var hit)) return hit;
        var col = tc.TestMethod.TestClass.TestCollection; var ck = col.UniqueID.ToString();
        if (!ColFix.TryGetValue(ck, out var colMap)) { colMap = []; if (col.CollectionDefinition is not null && _testAsm.GetType(col.CollectionDefinition.Name) is { } def) foreach (var ft in FixTypes(def, typeof(ICollectionFixture<>))) colMap[ft] = await CreateFixAsync(ft); ColFix[ck] = colMap; }
        var ct = _testAsm.GetType(cls) ?? throw new InvalidOperationException($"type not found: {cls}");
        if (!ClsFix.TryGetValue(cls, out var clsMap)) { clsMap = []; foreach (var ft in FixTypes(ct, typeof(IClassFixture<>))) clsMap[ft] = await CreateFixAsync(ft); ClsFix[cls] = clsMap; }
        var ctors = ct.GetConstructors();
        return CtorCache[cls] = ctors.Length == 0 ? [] : ctors[0].GetParameters().Select(p => p.ParameterType == typeof(ITestOutputHelper) ? new NullTestOutput() : clsMap.Values.FirstOrDefault(p.ParameterType.IsInstanceOfType) ?? colMap.Values.FirstOrDefault(p.ParameterType.IsInstanceOfType) ?? throw new InvalidOperationException($"cannot resolve {p.ParameterType.Name} for {cls}")).ToArray();
    }
    private static IEnumerable<Type> FixTypes(Type o, Type iface) => o.GetInterfaces().Where(i => i.IsGenericType && i.GetGenericTypeDefinition() == iface).Select(i => i.GetGenericArguments()[0]);
    private static async Task<object> CreateFixAsync(Type t) { var i = t.GetConstructor([typeof(IMessageSink)]) is { } c ? c.Invoke([SilentSink.Instance]) : Activator.CreateInstance(t)!; if (i is IAsyncLifetime l) await l.InitializeAsync(); return i; }
    private static IEnumerable<object> AllFixtures() => ColFix.Values.Concat(ClsFix.Values).SelectMany(d => d.Values);

    private static Assembly LoadExact(string path)
    {
        var asm = Assembly.Load(AssemblyName.GetAssemblyName(path));
        if (!string.Equals(Path.GetFullPath(asm.Location), Path.GetFullPath(path), StringComparison.Ordinal))
            throw new InvalidOperationException($"{asm.GetName().Name} resolved to {asm.Location}, expected {path}");
        return asm;
    }

    private static string TcSession() => _sid ??= AppDomain.CurrentDomain.GetAssemblies()
        .FirstOrDefault(a => a.GetName().Name == "Testcontainers")?
        .GetType("DotNet.Testcontainers.Containers.ResourceReaper")?
        .GetProperty("DefaultSessionId", BindingFlags.Static | BindingFlags.Public)?.GetValue(null)?.ToString();

    // Fast dirty-table DELETE reset under session_replication_role='replica' (~1-3ms vs ~244ms TRUNCATE CASCADE).
    // Falls back to WAL_LOG template clone automatically if any test runs DDL.
    private static class DbResetter
    {
        private static bool _ready, _noPg;
        private static string _testCs, _adminCs, _dbName;
        private static Type _connT, _cmdT;
        private static object _resetConn;

        public static async Task<double> ResetOrInitAsync(IEnumerable<object> fixtures)
        {
            if (_noPg) return -1;
            if (!_ready)
            {
                var cs = fixtures.Select(f => f.GetType().GetProperty("ConnectionString")?.GetValue(f) as string)
                    .FirstOrDefault(s => s is not null && s.Contains("Host=", StringComparison.OrdinalIgnoreCase));
                var npgsql = AppDomain.CurrentDomain.GetAssemblies().FirstOrDefault(a => a.GetName().Name == "Npgsql");
                if (cs is null || npgsql is null) { _noPg = true; return -1; }
                _connT = npgsql.GetType("Npgsql.NpgsqlConnection", true)!; _cmdT = npgsql.GetType("Npgsql.NpgsqlCommand", true)!;
                var bT = npgsql.GetType("Npgsql.NpgsqlConnectionStringBuilder", true)!;
                var b = Activator.CreateInstance(bT, [cs])!;
                var dbP = bT.GetProperty("Database")!; _dbName = (string)dbP.GetValue(b)!;
                bT.GetProperty("Pooling")!.SetValue(b, false); _testCs = b.ToString()!;
                dbP.SetValue(b, "postgres"); _adminCs = b.ToString()!;
                await InitOnceAsync(); _ready = true; return -1;
            }
            var sw = Stopwatch.StartNew();
            if (Convert.ToInt32(await ScalarAsync(_resetConn, "SELECT _fm_meta.reset_db()")) < 0)
            { await RecreateFromTemplateAsync(); await InstallMetaAsync(); }
            return sw.Elapsed.TotalMilliseconds;
        }

        private static async Task InitOnceAsync()
        {
            ClearPools();
            await using var admin = await OpenAsync(_adminCs);
            try { await ExecAsync(admin, "ALTER SYSTEM SET fsync=off; ALTER SYSTEM SET synchronous_commit=off; ALTER SYSTEM SET full_page_writes=off; SELECT pg_reload_conf();"); } catch { }
            await ExecAsync(admin, "DROP DATABASE IF EXISTS fm_tpl WITH (FORCE)");
            await ExecAsync(admin, $"SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname='{_dbName}' AND pid<>pg_backend_pid()");
            await ExecAsync(admin, $"CREATE DATABASE fm_tpl TEMPLATE \"{_dbName}\"");
            await InstallMetaAsync();
        }

        private static async Task RecreateFromTemplateAsync()
        {
            if (_resetConn is IAsyncDisposable d) await d.DisposeAsync();
            _resetConn = null; ClearPools();
            await using var admin = await OpenAsync(_adminCs);
            await ExecAsync(admin, $"DROP DATABASE \"{_dbName}\" WITH (FORCE)");
            await ExecAsync(admin, $"CREATE DATABASE \"{_dbName}\" TEMPLATE fm_tpl STRATEGY WAL_LOG");
        }

        private static async Task InstallMetaAsync()
        {
            _resetConn = await OpenAsync(_testCs);
            await ExecAsync(_resetConn, """
                DROP SCHEMA IF EXISTS _fm_meta CASCADE;
                CREATE SCHEMA _fm_meta;
                CREATE UNLOGGED TABLE _fm_meta.dirty (tbl text PRIMARY KEY);
                CREATE UNLOGGED TABLE _fm_meta.seeded (tbl text PRIMARY KEY);
                CREATE UNLOGGED TABLE _fm_meta.seqs (tbl text, seq text);
                CREATE UNLOGGED TABLE _fm_meta.ddl_flag (dirty bool);
                CREATE FUNCTION _fm_meta.mark_dirty() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN INSERT INTO _fm_meta.dirty VALUES (TG_TABLE_NAME) ON CONFLICT DO NOTHING; RETURN NULL; END $$;
                CREATE FUNCTION _fm_meta.mark_ddl() RETURNS event_trigger LANGUAGE plpgsql AS $$
                BEGIN INSERT INTO _fm_meta.ddl_flag VALUES (true); END $$;
                DO $$
                DECLARE t record; has_row bool;
                BEGIN
                  INSERT INTO _fm_meta.seqs
                    SELECT c.relname, format('public.%I', s.relname) FROM pg_class s
                    JOIN pg_depend d ON d.objid=s.oid JOIN pg_class c ON c.oid=d.refobjid
                    JOIN pg_namespace n ON n.oid=c.relnamespace
                    WHERE s.relkind='S' AND n.nspname='public' AND d.deptype IN ('a','i');
                  FOR t IN SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='public' AND c.relkind='r' LOOP
                    EXECUTE format('SELECT EXISTS (SELECT 1 FROM public.%I LIMIT 1)', t.relname) INTO has_row;
                    IF has_row THEN
                      EXECUTE format('CREATE TABLE _fm_meta.%I AS TABLE public.%I', t.relname, t.relname);
                      INSERT INTO _fm_meta.seeded VALUES (t.relname);
                    END IF;
                    EXECUTE format('CREATE TRIGGER _fm_trg AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON public.%I FOR EACH STATEMENT EXECUTE FUNCTION _fm_meta.mark_dirty()', t.relname);
                  END LOOP;
                END $$;
                CREATE FUNCTION _fm_meta.reset_db() RETURNS int LANGUAGE plpgsql AS $$
                DECLARE r record; q record; cnt int := 0;
                BEGIN
                  IF EXISTS (SELECT 1 FROM _fm_meta.ddl_flag) THEN RETURN -1; END IF;
                  IF NOT EXISTS (SELECT 1 FROM _fm_meta.dirty) THEN RETURN 0; END IF;
                  IF EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND state<>'idle') THEN
                    PERFORM pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND state<>'idle';
                  END IF;
                  PERFORM set_config('session_replication_role', 'replica', true);
                  FOR r IN SELECT d.tbl, (s.tbl IS NOT NULL) AS is_seed FROM _fm_meta.dirty d LEFT JOIN _fm_meta.seeded s ON s.tbl=d.tbl LOOP
                    EXECUTE format('DELETE FROM public.%I', r.tbl);
                    IF r.is_seed THEN EXECUTE format('INSERT INTO public.%I OVERRIDING SYSTEM VALUE SELECT * FROM _fm_meta.%I', r.tbl, r.tbl); END IF;
                    FOR q IN SELECT seq FROM _fm_meta.seqs WHERE tbl=r.tbl LOOP EXECUTE format('ALTER SEQUENCE %s RESTART', q.seq); END LOOP;
                    cnt := cnt + 1;
                  END LOOP;
                  PERFORM set_config('session_replication_role', 'origin', true);
                  TRUNCATE _fm_meta.dirty;
                  RETURN cnt;
                END $$;
                """);
            try { await ExecAsync(_resetConn, "DROP EVENT TRIGGER IF EXISTS _fm_ddl_trg; CREATE EVENT TRIGGER _fm_ddl_trg ON ddl_command_end WHEN TAG IN ('CREATE TABLE','ALTER TABLE','DROP TABLE','CREATE INDEX','DROP INDEX') EXECUTE FUNCTION _fm_meta.mark_ddl();"); } catch { }
        }

        private static async Task<IAsyncDisposable> OpenAsync(string cs)
        {
            var conn = Activator.CreateInstance(_connT, [cs])!;
            await (Task)_connT.GetMethod("OpenAsync", [typeof(CancellationToken)])!.Invoke(conn, [CancellationToken.None])!;
            return (IAsyncDisposable)conn;
        }
        private static async Task ExecAsync(object c, string sql) { await using var cmd = (IAsyncDisposable)Activator.CreateInstance(_cmdT, [sql, c])!; await (Task)_cmdT.GetMethod("ExecuteNonQueryAsync", [typeof(CancellationToken)])!.Invoke(cmd, [CancellationToken.None])!; }
        private static async Task<object> ScalarAsync(object c, string sql) { await using var cmd = (IAsyncDisposable)Activator.CreateInstance(_cmdT, [sql, c])!; return await (Task<object>)_cmdT.GetMethod("ExecuteScalarAsync", [typeof(CancellationToken)])!.Invoke(cmd, [CancellationToken.None])!; }
        private static void ClearPools() => _connT?.GetMethod("ClearAllPools", BindingFlags.Public | BindingFlags.Static)?.Invoke(null, null);
    }

    private sealed class CopyBus : IMessageBus
    {
        public bool Failed; public string Failure;
        public void Fail(string t) { Failed = true; Failure ??= t; }
        public bool QueueMessage(IMessageSinkMessage m) { if (m is ITestFailed f) Fail($"{f.Test.DisplayName}: {string.Join(" | ", f.Messages)}"); return true; }
        public void Dispose() { }
    }
    private sealed class Options : ITestFrameworkDiscoveryOptions, ITestFrameworkExecutionOptions
    {
        private readonly Dictionary<string, object> _v = [];
        public TValue GetValue<TValue>(string name) => _v.TryGetValue(name, out var x) ? (TValue)x : default;
        public void SetValue<TValue>(string name, TValue value) => _v[name] = value;
    }
    private sealed class SilentSink : IMessageSink { public static readonly SilentSink Instance = new(); public bool OnMessage(IMessageSinkMessage m) => true; }
    private sealed class NullTestOutput : ITestOutputHelper { public void WriteLine(string m) { } public void WriteLine(string f, params object[] a) { } }
    private sealed class DiscoverySink : IMessageSink
    {
        private readonly ManualResetEventSlim _done = new(false);
        public List<ITestCase> Cases { get; } = [];
        public bool OnMessage(IMessageSinkMessage m) { if (m is ITestCaseDiscoveryMessage d) Cases.Add(d.TestCase); else if (m is IDiscoveryCompleteMessage) _done.Set(); return true; }
        public void Wait() { if (!_done.Wait(TimeSpan.FromMinutes(5))) throw new TimeoutException("discovery timeout"); }
    }
}
