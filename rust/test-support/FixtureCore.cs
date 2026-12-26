using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

class FixtureCore {
    static readonly object Gate = new object();
    static string current;
    static string eventFile;
    static int active;
    static int requestDelay;
    // Dedicated one-node overlap probe. No response until all distinct sites arrive.
    static readonly HashSet<string> Sites = new HashSet<string>();
    static readonly ManualResetEvent SitesReady = new ManualResetEvent(false);
    static readonly int RequiredSites = int.Parse(Environment.GetEnvironmentVariable("CNODES_FIXTURE_SITES") ?? "0");

    static int delayCalls;
    static int slowFirst;
    static bool failSwitch;
    static bool isSecondary;
    static string laneId = "";
    static bool directMode;
    static readonly Dictionary<string, string> UserPass = new Dictionary<string, string>();
    static readonly Dictionary<string, string> UserProxy = new Dictionary<string, string>();
    static readonly Dictionary<string, int> NodeActive = new Dictionary<string, int>();

    // Sample only this run's CLI and the two fixture PIDs. Never inspect live services.
    static int Measure(int pid, string folder) {
        long peak = 0;
        var timer = Stopwatch.StartNew();
        using (var cli = Process.GetProcessById(pid)) {
            while (!cli.HasExited && timer.Elapsed.TotalHours < 2) {
                try {
                    cli.Refresh();
                    long total = cli.WorkingSet64;
                    foreach (var path in Directory.GetFiles(folder, "*.pid")) {
                        int id;
                        if (!File.Exists(path) || !int.TryParse(File.ReadAllText(path),out id)) continue;
                        using (var child = Process.GetProcessById(id)) {
                            total += child.WorkingSet64;
                        }
                    }
                    peak = Math.Max(peak, total);
                } catch (IOException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
                Thread.Sleep(200);
            }
        }
        File.WriteAllText(Path.Combine(folder, "peak.txt"), peak.ToString());
        return peak > 0 ? 0 : 1;
    }

    static int Main(string[] args) {
        if (args[0] == "--measure") return Measure(int.Parse(args[1]), args[2]);
        if (args[0] == "--interrupt-run") return InterruptRun(args[1], args[2], args[3]);
        if (args[0] == "--nested-job-run") return NestedJobRun(args);
        string config = args[Array.IndexOf(args, "-f") + 1];
        bool secondary = Path.GetFileName(config).Contains("scan-exit");
        bool handshake = Path.GetFileName(config).Contains("scan-hs");
        string lane = Regex.Match(Path.GetFileName(config), @"scan-exit-(\d+)").Groups[1].Value;
        isSecondary = secondary;
        laneId = lane;
        string folder = Environment.GetEnvironmentVariable("CNODES_FIXTURE_DIR");
        string crash = Environment.GetEnvironmentVariable("CNODES_CRASH_PHASE");
        if (crash != null) {
            new Thread(() => {Thread.Sleep(20000); Environment.Exit(0);}) {IsBackground=true}.Start();
        }
        if (args[0] == "-t") {
            if (crash == "test") {
                File.WriteAllText(Path.Combine(folder,"check.pid"),Process.GetCurrentProcess().Id.ToString());
                Thread.Sleep(15000);
            }
            if (secondary && Array.IndexOf((Environment.GetEnvironmentVariable("CNODES_FAIL_LANES")??"").Split(','),lane)>=0) return 1;
            if (secondary && Environment.GetEnvironmentVariable("CNODES_FAIL_SECONDARY") == "1") {
                Console.WriteLine("secondary unavailable");
                return 1;
            }
            string testText = File.ReadAllText(config);
            if (Regex.IsMatch(testText, @"(?m)^listeners:") && Environment.GetEnvironmentVariable("CNODES_REJECT_IN_USER") == "1") {
                Console.WriteLine("Parse config error: invalid rule IN-USER");
                return 1;
            }
            Console.WriteLine("test is successful");
            return 0;
        }
        failSwitch = secondary && Environment.GetEnvironmentVariable("CNODES_FAIL_SWITCH") == "1";
        string text = File.ReadAllText(config);
        directMode = Regex.IsMatch(text, @"(?m)^listeners:");
        int controllerPort = int.Parse(Regex.Match(text, @"external-controller:.*:(\d+)").Groups[1].Value);
        int mixedPort;
        var mixedMatch = Regex.Match(text, @"(?m)^mixed-port:\s*(\d+)");
        if (mixedMatch.Success) {
            mixedPort = int.Parse(mixedMatch.Groups[1].Value);
        } else {
            var listenerSection = Regex.Match(text, @"(?s)(?m)^listeners:.*?(?=^[a-zA-Z0-9_-]+:|\z)").Value;
            mixedPort = int.Parse(Regex.Match(listenerSection, @"\bport:\s*(\d+)").Groups[1].Value);
        }
        if (directMode) {
            foreach (Match m in Regex.Matches(text, @"username:\s*'?([^'\r\n""]+)'?\s*\r?\n\s*password:\s*'?([^'\r\n""]+)'?")) {
                UserPass[m.Groups[1].Value.Trim()] = m.Groups[2].Value.Trim();
            }
            foreach (Match m in Regex.Matches(text, @"(?m)^\s*-\s*['""]?IN-USER,([^,\r\n'""]+),([^,\r\n'""]+)['""]?\s*$")) {
                UserProxy[m.Groups[1].Value.Trim()] = m.Groups[2].Value.Trim();
            }
        }
        requestDelay = int.Parse(Environment.GetEnvironmentVariable("CNODES_FIXTURE_DELAY") ?? "550");
        eventFile = Path.Combine(Environment.GetEnvironmentVariable("CNODES_FIXTURE_DIR"),
                                 (secondary ? "secondary"+(lane=="1"?"":lane) : handshake ? "handshake" : "primary") + ".tsv");
        File.WriteAllText(Path.ChangeExtension(eventFile, ".pid"), Process.GetCurrentProcess().Id.ToString());
        Event("pid", Process.GetCurrentProcess().Id.ToString(), controllerPort.ToString(), mixedPort.ToString());
        // Blocking fixture handlers must not wait for CLR pool growth on a two-core runner.
        int workers, io;
        ThreadPool.GetMinThreads(out workers, out io);
        if (!ThreadPool.SetMinThreads(Math.Max(workers, 48), io))
            throw new InvalidOperationException("Cannot provision fixture worker threads");
        var mixed = Start(mixedPort);
        var controller = Start(controllerPort);
        new Thread(() => Accept(mixed, Proxy)) { IsBackground = true }.Start();
        Accept(controller, Controller);
        return 0;
    }

    static TcpListener Start(int port) {
        var listener = new TcpListener(IPAddress.Loopback, port);
        listener.Start();
        return listener;
    }

    static void Accept(TcpListener listener, Action<NetworkStream, string, string, string> handle) {
        while (true) {
            var client = listener.AcceptTcpClient();
            ThreadPool.QueueUserWorkItem(_ => {
                using (client) {
                    try {
                        client.ReceiveTimeout = 5000;
                        using (var stream = client.GetStream()) {
                            var reader = new StreamReader(stream, Encoding.UTF8);
                            string line = reader.ReadLine();
                            if (line == null) return;
                            string header;
                            string proxyAuth = null;
                            int length = 0;
                            while (!string.IsNullOrEmpty(header = reader.ReadLine())) {
                                if (header.StartsWith("Content-Length:", StringComparison.OrdinalIgnoreCase))
                                    length = int.Parse(header.Substring(15));
                                else if (header.StartsWith("Proxy-Authorization:", StringComparison.OrdinalIgnoreCase))
                                    proxyAuth = header.Substring(20).Trim();
                            }
                            var body = new char[length];
                            if (length > 0) reader.ReadBlock(body, 0, length);
                            handle(stream, line, new string(body), proxyAuth);
                        }
                    } catch (IOException) {} catch (SocketException) {}
                }
            });
        }
    }

    static void Controller(NetworkStream stream, string line, string body, string proxyAuth) {
        if (line.StartsWith("GET /proxies/GLOBAL ")) {
            lock (Gate) Respond(stream,"200 OK","{\"now\":\""+current+"\"}");
            return;
        }
        if (line.StartsWith("PUT /proxies/GLOBAL ")) {
            if (Environment.GetEnvironmentVariable("CNODES_PRIMARY_FAULT") == "switch" && !failSwitch) { Respond(stream,"503 Service Unavailable",""); return; }
            if (isSecondary && !string.IsNullOrEmpty(laneId)) {
                string failLanes = Environment.GetEnvironmentVariable("CNODES_FAIL_SWITCH_LANES") ?? "";
                if (Array.IndexOf(failLanes.Split(','), laneId) >= 0) {
                    lock (Gate) {
                        string dir = Environment.GetEnvironmentVariable("CNODES_FIXTURE_DIR");
                        string flag = Path.Combine(dir, "lane-" + laneId + "-failed.flag");
                        if (failSwitch || !File.Exists(flag)) {
                            File.WriteAllText(flag, "1");
                            failSwitch = true;
                        }
                    }
                }
            }
            if (failSwitch) { Respond(stream, "503 Service Unavailable", ""); return; }
            lock (Gate) {
                current = Regex.Match(body, "\"name\"\\s*:\\s*\"([^\"]+)\"").Groups[1].Value;
                Event("switch", current, active.ToString());
            }
        }
        if (line.Contains("/delay?") && eventFile.EndsWith("handshake.tsv") && Environment.GetEnvironmentVariable("CNODES_FAIL_HS")=="1") {
            Respond(stream,"503 Service Unavailable","");return;
        }
        if (line.Contains("/delay?") && Environment.GetEnvironmentVariable("CNODES_SLOW_FIRST")=="1" &&
            Interlocked.Increment(ref slowFirst)==1) Thread.Sleep(900);
        if (line.Contains("/delay?") && Environment.GetEnvironmentVariable("CNODES_INTERRUPT_DELAY") != null) {
            int threshold = int.Parse(Environment.GetEnvironmentVariable("CNODES_INTERRUPT_DELAY"));
            if (Interlocked.Increment(ref delayCalls) == threshold) {
                Event("begin", "delay", threshold.ToString());
                Thread.Sleep(4000);
            }
        }
        if (line.Contains("/delay?") && Environment.GetEnvironmentVariable("CNODES_PRIMARY_FAULT") == "delay") {Respond(stream,"503 Service Unavailable","");return;}
        string payload = line.Contains("/delay?") ? "{\"delay\":173}" : "{\"version\":\"fixture\"}";
        Respond(stream, "200 OK", payload);
    }

    static void Proxy(NetworkStream stream, string line, string body, string proxyAuth) {
        if (directMode) {
            if (string.IsNullOrEmpty(proxyAuth) || !proxyAuth.StartsWith("Basic ", StringComparison.OrdinalIgnoreCase)) {
                Respond(stream, "407 Proxy Authentication Required", "");
                return;
            }
            string decoded;
            try {
                decoded = Encoding.UTF8.GetString(Convert.FromBase64String(proxyAuth.Substring(6).Trim()));
            } catch {
                Respond(stream, "403 Forbidden", "");
                return;
            }
            int sep = decoded.IndexOf(':');
            if (sep <= 0) {
                Respond(stream, "403 Forbidden", "");
                return;
            }
            string user = decoded.Substring(0, sep);
            string pass = decoded.Substring(sep + 1);
            string expectedPass;
            string target;
            if (!UserPass.TryGetValue(user, out expectedPass) || expectedPass != pass || !UserProxy.TryGetValue(user, out target)) {
                Respond(stream, "403 Forbidden", "");
                return;
            }
            lock (Gate) {
                int cur;
                NodeActive.TryGetValue(target, out cur);
                cur++;
                NodeActive[target] = cur;
                Event("begin", target, line.Split(' ')[1], cur.ToString(), user);
            }
            if (RequiredSites > 0) {
                lock (Gate) {
                    Sites.Add(line.Split(' ')[1]);
                    if (Sites.Count == RequiredSites) SitesReady.Set();
                }
                if (!SitesReady.WaitOne(3000)) {
                    lock (Gate) Event("overlap-timeout", target);
                }
            }
            if (Environment.GetEnvironmentVariable("CNODES_TIMEOUT_BURST") == "1") {
                lock (Gate) Event("stall", target);
                Thread.Sleep(12500);
                lock (Gate) NodeActive[target]--;
                return;
            }
            Thread.Sleep(requestDelay);
            lock (Gate) {
                int left = --NodeActive[target];
                Event("end", target, target, left.ToString(), user);
            }
            Respond(stream, "502 Bad Gateway", "");
            return;
        }
        string started;
        lock (Gate) {
            started = current;
            Event("begin", started, line.Split(' ')[1], (++active).ToString());
        }
        if (Environment.GetEnvironmentVariable("CNODES_TIMEOUT_BURST")=="1") {
            // Stall the CONNECTs on both lanes. Let the client hit its own deadline.
            lock (Gate) Event("stall",started);
            Thread.Sleep(12500);
            lock (Gate) active--;
            return;
        }
        Thread.Sleep(requestDelay);
        lock (Gate) {
            Event("end", started, current, (--active).ToString());
        }
        Respond(stream, "502 Bad Gateway", "");
    }

    static void Respond(NetworkStream stream, string status, string body) {
        var bodyBytes = Encoding.UTF8.GetBytes(body);
        var header = "HTTP/1.1 " + status + "\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: " +
                     bodyBytes.Length + "\r\n\r\n";
        var headerBytes = Encoding.ASCII.GetBytes(header);
        stream.Write(headerBytes, 0, headerBytes.Length);
        if (bodyBytes.Length > 0) stream.Write(bodyBytes, 0, bodyBytes.Length);
    }

    static void Event(params string[] parts) {
        File.AppendAllText(eventFile, string.Join("\t", parts) + Environment.NewLine);
    }

    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct Startup {
        public int cb;
        public string reserved, desktop, title;
        public int x, y, xSize, ySize, charsX, charsY, fill, flags;
        public short showWindow, reservedSize;
        public IntPtr reserved2, stdin, stdout, stderr;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct ProcessInfo { public IntPtr process, thread; public int pid, threadId; }

    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool CreateProcess(string name, StringBuilder command, IntPtr processAttr,
        IntPtr threadAttr, bool inherit, uint flags, IntPtr env, string cwd, ref Startup si, out ProcessInfo pi);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool AttachConsole(int pid);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool GenerateConsoleCtrlEvent(int evt, int group);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool SetConsoleCtrlHandler(IntPtr handler, bool add);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr handle, uint timeout);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr handle, out uint code);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr handle, uint code);

    static int InterruptRun(string exe, string args, string eventPath) {
        // Clear any inherited IGNORE_CTRL_C attribute from non-interactive hosts.
        SetConsoleCtrlHandler(IntPtr.Zero, false);
        var si = new Startup { cb = Marshal.SizeOf(typeof(Startup)), flags = 1, showWindow = 0 };
        ProcessInfo pi;
        if (!CreateProcess(exe, new StringBuilder("\"" + exe + "\" " + args), IntPtr.Zero,
                IntPtr.Zero, false, 0x10, IntPtr.Zero, null, ref si, out pi)) return 71;
        try {
            var elapsed = Stopwatch.StartNew();
            while (elapsed.ElapsedMilliseconds < 20000) {
                if (WaitForSingleObject(pi.process, 40) == 0) return 72;
                if (File.Exists(eventPath)) {
                    try {
                        using (var stream = new FileStream(eventPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
                        using (var reader = new StreamReader(stream)) {
                            if (reader.ReadToEnd().Contains("begin\t")) break;
                        }
                    } catch(IOException) {}
                }
            }
            if (elapsed.ElapsedMilliseconds >= 20000) return 73;
            FreeConsole();
            if (!AttachConsole(pi.pid)) return 74;
            // Keep the signal helper alive so it can return the child's exit status.
            Handler handler = control => true;
            if (!InstallHandler(handler, true) || !GenerateConsoleCtrlEvent(0, 0)) return 75;
            if (WaitForSingleObject(pi.process, 15000) != 0) return 76;
            GC.KeepAlive(handler);
            uint code;
            GetExitCodeProcess(pi.process, out code);
            return (int)code;
        } finally {
            if (WaitForSingleObject(pi.process, 0) != 0) TerminateProcess(pi.process, 79);
            CloseHandle(pi.thread);
            CloseHandle(pi.process);
        }
    }

    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern IntPtr CreateJobObjectW(IntPtr attr, string name);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll")]
    static extern IntPtr GetCurrentProcess();

    static int NestedJobRun(string[] args) {
        IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero) return 81;
        try {
            if (!AssignProcessToJobObject(job, GetCurrentProcess())) return 82;
            var psi = new ProcessStartInfo {
                FileName = args[1],
                UseShellExecute = false,
                CreateNoWindow = true,
            };
            var sb = new StringBuilder();
            for (int i = 2; i < args.Length; i++) {
                if (sb.Length > 0) sb.Append(' ');
                sb.Append('"').Append(args[i]).Append('"');
            }
            psi.Arguments = sb.ToString();
            using (var proc = Process.Start(psi)) {
                if (proc == null) return 83;
                proc.WaitForExit();
                return proc.ExitCode;
            }
        } finally {
            CloseHandle(job);
        }
    }

    delegate bool Handler(int control);
    [DllImport("kernel32.dll", EntryPoint="SetConsoleCtrlHandler", SetLastError=true)]
    static extern bool InstallHandler(Handler handler, bool add);
}
