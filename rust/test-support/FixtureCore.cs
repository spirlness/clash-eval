using System;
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
    static int delayCalls;
    static bool failSwitch;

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
        string config = args[Array.IndexOf(args, "-f") + 1];
        bool secondary = Path.GetFileName(config).Contains("scan-exit");
        if (args[0] == "-t") {
            if (secondary && Environment.GetEnvironmentVariable("CNODES_FAIL_SECONDARY") == "1") {
                Console.WriteLine("secondary unavailable");
                return 1;
            }
            Console.WriteLine("test is successful");
            return 0;
        }
        failSwitch = secondary && Environment.GetEnvironmentVariable("CNODES_FAIL_SWITCH") == "1";
        string text = File.ReadAllText(config);
        int controllerPort = int.Parse(Regex.Match(text, @"external-controller:.*:(\d+)").Groups[1].Value);
        int mixedPort = int.Parse(Regex.Match(text, @"mixed-port:\s*(\d+)").Groups[1].Value);
        requestDelay = int.Parse(Environment.GetEnvironmentVariable("CNODES_FIXTURE_DELAY") ?? "550");
        string lane = Regex.Match(Path.GetFileName(config), @"scan-exit-(\d+)").Groups[1].Value;
        eventFile = Path.Combine(Environment.GetEnvironmentVariable("CNODES_FIXTURE_DIR"),
                                 (secondary ? "secondary"+(lane=="1"?"":lane) : "primary") + ".tsv");
        File.WriteAllText(Path.ChangeExtension(eventFile, ".pid"), Process.GetCurrentProcess().Id.ToString());
        Event("pid", Process.GetCurrentProcess().Id.ToString(), controllerPort.ToString(), mixedPort.ToString());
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

    static void Accept(TcpListener listener, Action<NetworkStream, string, string> handle) {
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
                            int length = 0;
                            while (!string.IsNullOrEmpty(header = reader.ReadLine())) {
                                if (header.StartsWith("Content-Length:", StringComparison.OrdinalIgnoreCase))
                                    length = int.Parse(header.Substring(15));
                            }
                            var body = new char[length];
                            if (length > 0) reader.ReadBlock(body, 0, length);
                            handle(stream, line, new string(body));
                        }
                    } catch (IOException) {} catch (SocketException) {}
                }
            });
        }
    }

    static void Controller(NetworkStream stream, string line, string body) {
        if (line.StartsWith("PUT /proxies/GLOBAL ")) {
            if (failSwitch) { Respond(stream, "503 Service Unavailable", ""); return; }
            lock (Gate) {
                current = Regex.Match(body, "\"name\"\\s*:\\s*\"([^\"]+)\"").Groups[1].Value;
                Event("switch", current, active.ToString());
            }
        }
        if (line.Contains("/delay?") && Environment.GetEnvironmentVariable("CNODES_INTERRUPT_DELAY") != null) {
            int threshold = int.Parse(Environment.GetEnvironmentVariable("CNODES_INTERRUPT_DELAY"));
            if (Interlocked.Increment(ref delayCalls) == threshold) {
                Event("begin", "delay", threshold.ToString());
                Thread.Sleep(4000);
            }
        }
        string payload = line.Contains("/delay?") ? "{\"delay\":173}" : "{\"version\":\"fixture\"}";
        Respond(stream, "200 OK", payload);
    }

    static void Proxy(NetworkStream stream, string line, string body) {
        string started;
        lock (Gate) {
            started = current;
            Event("begin", started, line.Split(' ')[1], (++active).ToString());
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

    delegate bool Handler(int control);
    [DllImport("kernel32.dll", EntryPoint="SetConsoleCtrlHandler", SetLastError=true)]
    static extern bool InstallHandler(Handler handler, bool add);
}
