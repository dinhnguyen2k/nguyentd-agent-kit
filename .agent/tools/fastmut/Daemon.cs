using System;
using System.IO;
using System.Linq;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading;

namespace FastMut;

// One warm daemon per (SUT, test) pair; streams JSON events via RunContext (no Console redirection).
internal static class Daemon
{
    private static readonly string SockRoot = Environment.GetEnvironmentVariable("FASTMUT_SOCK_DIR") ?? Path.Combine(Program.Root, "sock");
    private static readonly TimeSpan IdleExit = TimeSpan.FromMinutes(30);
    private const int ProtocolVersion = 4;

    private static string BuildStamp()
    {
        var fi = new FileInfo(typeof(Daemon).Assembly.Location);
        return Convert.ToHexString(SHA1.HashData(Encoding.UTF8.GetBytes($"{ProtocolVersion}|{fi.Length}|{fi.LastWriteTimeUtc.Ticks}")))[..8];
    }

    private static string SockPath(string sut, string test) => Path.Combine(SockRoot, Program.Key(sut + "|" + test) + "-" + BuildStamp() + ".sock");

    public static int Run(string[] args)
    {
        var pos = Program.Positionals(args);
        if (pos.Count != 3) return Program.Execute(args, new RunContext(Console.Out, Console.Error, CancellationToken.None, Program.EnvVars(), null));
        var sock = SockPath(Path.GetFullPath(pos[0]), Path.GetFullPath(pos[2]));
        var id = Guid.NewGuid().ToString("N");
        var req = JsonSerializer.Serialize(new { op = "run", id, args, cwd = Directory.GetCurrentDirectory(), env = Program.EnvVars() });
        try
        {
            var s = Connect(sock);
            if (s is null) { StartDetached(sock); s = AwaitDaemon(sock); }
            return Exchange(s, sock, id, req);
        }
        catch (Exception e) when (e is IOException or SocketException or InvalidOperationException)
        { Console.Error.WriteLine($"cogain-mutate: fastmut daemon error: {e.Message}"); return 1; }
    }

    public static int Stop(string sut, string test)
    {
        var key = Program.Key(Path.GetFullPath(sut) + "|" + Path.GetFullPath(test));
        var socks = Directory.Exists(SockRoot) ? Directory.GetFiles(SockRoot, key + "*.sock") : [];
        if (Environment.GetEnvironmentVariable("FASTMUT_FORCE") != "1")
            foreach (var s in socks)
            {
                if (!File.Exists(s + ".busy") || Connect(s) is not { } probe) continue;
                probe.Dispose();
                var busy = JsonDocument.Parse(File.ReadAllText(s + ".busy")).RootElement;
                Console.Error.WriteLine($"fastmut: daemon đang phục vụ {busy.GetProperty("file").GetString()} từ {busy.GetProperty("since").GetString()}; dùng --force nếu chắc chắn");
                return 1;
            }
        var stopped = socks.Count(s => Connect(s) is { } c && Exchange(c, s, "", "{\"op\":\"stop\"}") == 0);
        Console.WriteLine(stopped == 0 ? "no fastmut daemon running for this pair" : $"fastmut daemon stopped ({stopped})");
        return 0;
    }

    private static Socket Connect(string sock) { var s = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified); try { s.Connect(new UnixDomainSocketEndPoint(sock)); return s; } catch (SocketException) { s.Dispose(); return null; } }
    private static Socket AwaitDaemon(string sock) { var d = DateTime.UtcNow.AddSeconds(120); while (true) { if (Connect(sock) is { } s) return s; if (DateTime.UtcNow > d) throw new InvalidOperationException($"fastmut daemon did not start; see {sock}.log"); Thread.Sleep(40); } }

    private static int Exchange(Socket s, string sock, string id, string req)
    {
        using var ns = new NetworkStream(s, true);
        using (var w = new StreamWriter(ns, leaveOpen: true) { AutoFlush = true }) w.WriteLine(req);
        var settled = false;
        using var timer = new Timer(_ =>
        {
            if (settled || !File.Exists(sock + ".busy")) return;
            try
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(sock + ".busy"));
                settled = true;
                if (doc.RootElement.GetProperty("id").GetString() != id)
                    Console.Error.WriteLine($"[fastmut] daemon bận: {doc.RootElement.GetProperty("file").GetString()} từ {doc.RootElement.GetProperty("since").GetString()}, đang chờ");
            }
            catch (IOException) { }
        }, null, 0, 250);
        using var r = new StreamReader(ns, leaveOpen: true);
        while (true)
        {
            var line = r.ReadLine() ?? throw new IOException($"fastmut daemon closed the connection mid-request (see {sock}.log)");
            using var doc = JsonDocument.Parse(line);
            var ev = doc.RootElement;
            switch (ev.GetProperty("ev").GetString())
            {
                case "out": Console.Out.Write(ev.GetProperty("t").GetString()); Console.Out.Flush(); break;
                case "err": Console.Error.Write(ev.GetProperty("t").GetString()); Console.Error.Flush(); break;
                case "done": return ev.GetProperty("exit").GetInt32();
            }
        }
    }

    private static void StartDetached(string sock) { Directory.CreateDirectory(SockRoot); var psi = new System.Diagnostics.ProcessStartInfo("/bin/sh") { UseShellExecute = false }; foreach (var a in new[] { "-c", "setsid -f \"$0\" \"$1\" serve \"$2\" >>\"$3\" 2>&1 </dev/null", Environment.ProcessPath!, typeof(Daemon).Assembly.Location, sock, sock + ".log" }) psi.ArgumentList.Add(a); using var p = System.Diagnostics.Process.Start(psi)!; p.WaitForExit(); }

    public static int Serve(string sock)
    {
        Directory.CreateDirectory(SockRoot);
        FileStream lockFile;
        try { lockFile = new FileStream(sock + ".lock", FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None); }
        catch (IOException) { return 0; }
        using (lockFile)
        {
            if (File.Exists(sock)) File.Delete(sock);
            File.Delete(sock + ".busy");
            using var listener = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);
            listener.Bind(new UnixDomainSocketEndPoint(sock)); listener.Listen(8);
            var last = DateTime.UtcNow; var built = BuildStamp();
            var session = new ProjectSession();
            try
            {
                while (true)
                {
                    if (!listener.Poll(500_000, SelectMode.SelectRead))
                    { if (DateTime.UtcNow - last > IdleExit || BuildStamp() != built) break; continue; }
                    using var conn = listener.Accept();
                    var line = new StreamReader(new NetworkStream(conn, false), leaveOpen: true).ReadLine();
                    if (line is null) continue;
                    var stop = Handle(sock, conn, line, session);
                    last = DateTime.UtcNow;
                    if (stop || BuildStamp() != built) break;
                }
            }
            finally { session.Dispose(); if (File.Exists(sock)) File.Delete(sock); File.Delete(sock + ".busy"); }
        }
        return 0;
    }

    private static bool Handle(string sock, Socket conn, string line, ProjectSession session)
    {
        using var doc = JsonDocument.Parse(line);
        var root = doc.RootElement;
        using var ns = new NetworkStream(conn, false);
        var ch = new Channel(ns);
        // Dispose synchronously BEFORE replying done so --stop returns with 0 live containers!
        if (root.GetProperty("op").GetString() == "stop") { session.Dispose(); ch.Done(0); return true; }
        var id = root.GetProperty("id").GetString()!;
        var args = root.GetProperty("args").EnumerateArray().Select(e => e.GetString()!).ToArray();
        var env = root.GetProperty("env").EnumerateObject().ToDictionary(p => p.Name, p => p.Value.GetString()!);
        Directory.SetCurrentDirectory(root.GetProperty("cwd").GetString()!);
        using var cts = new CancellationTokenSource();
        using var watchStop = new CancellationTokenSource();
        var busy = sock + ".busy";
        File.WriteAllText(busy + ".tmp", JsonSerializer.Serialize(new { id, file = Program.Positionals(args)[1], since = DateTime.Now.ToString("HH:mm:ss") }));
        File.Move(busy + ".tmp", busy, true);
        var watcher = new Thread(() => { while (!watchStop.IsCancellationRequested) if (conn.Poll(50_000, SelectMode.SelectRead) && conn.Available == 0) { cts.Cancel(); return; } }) { IsBackground = true };
        watcher.Start();
        var ctx = new RunContext(new PipeWriter(ch, "out", cts), new PipeWriter(ch, "err", cts), cts.Token, env, session);
        int exit;
        try { exit = Program.Execute(args, ctx); }
        finally { ctx.Out.Flush(); ctx.Err.Flush(); watchStop.Cancel(); watcher.Join(); File.Delete(busy); }
        ch.Done(exit);
        return false;
    }

    private sealed class Channel(Stream ns)
    {
        private readonly StreamWriter _w = new(ns, leaveOpen: true) { AutoFlush = true };
        private readonly object _gate = new(); private bool _dead;
        public void Send(string ev, string text, CancellationTokenSource cts) { lock (_gate) { if (_dead) return; try { _w.WriteLine(JsonSerializer.Serialize(new { ev, t = text })); } catch (IOException) { _dead = true; cts.Cancel(); } } }
        public void Done(int exit) { lock (_gate) { if (_dead) return; try { _w.WriteLine(JsonSerializer.Serialize(new { ev = "done", exit })); } catch (IOException) { _dead = true; } } }
    }

    private sealed class PipeWriter(Channel ch, string ev, CancellationTokenSource cts) : TextWriter
    {
        private readonly StringBuilder _buf = new(); public override Encoding Encoding => Encoding.UTF8;
        public override void Write(char v) { _buf.Append(v); if (v == '\n') Flush(); }
        public override void Write(string v) { if (string.IsNullOrEmpty(v)) return; var nl = v.LastIndexOf('\n'); if (nl < 0) { _buf.Append(v); return; } _buf.Append(v, 0, nl + 1); Flush(); _buf.Append(v, nl + 1, v.Length - nl - 1); }
        public override void Flush() { if (_buf.Length == 0) return; var t = _buf.ToString(); _buf.Clear(); ch.Send(ev, t, cts); }
    }
}
