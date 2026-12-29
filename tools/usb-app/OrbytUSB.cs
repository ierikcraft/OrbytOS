// OrbytOS USB: writes OrbytOS to a USB stick. One .exe with both images inside, only their full
// blocks (tools/build_usb_app.py makes the package). It is compiled with the C# compiler that comes
// with Windows, which only knows C# 5.
//
// It only offers disks connected by USB that are not the one Windows runs from, and looks at the
// chosen one again right before erasing it. The first block, with the partitions, is written last,
// after checking all the others: until then Windows sees nothing to open.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.IO.Compression;
using System.Management;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

[assembly: AssemblyTitle("OrbytOS USB")]
[assembly: AssemblyProduct("OrbytOS USB")]
[assembly: AssemblyDescription("Graba OrbytOS en una memoria USB")]
[assembly: AssemblyVersion("1.0.0.0")]

static class Native
{
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern IntPtr CreateFile(string name, uint access, uint share, IntPtr sec, uint how, uint flags, IntPtr t);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool WriteFile(IntPtr h, byte[] b, int n, out int done, IntPtr o);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool ReadFile(IntPtr h, byte[] b, int n, out int done, IntPtr o);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool SetFilePointerEx(IntPtr h, long to, IntPtr now, uint how);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool FlushFileBuffers(IntPtr h);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")]
    public static extern uint SetThreadExecutionState(uint s);
}

/// What goes to the disk, block by block.
sealed class Target : IDisposable
{
    IntPtr h;
    public Target(string path)
    {
        h = Native.CreateFile(path, 0xC0000000, 3, IntPtr.Zero, 3, 0x80000000, IntPtr.Zero);
        if (h == new IntPtr(-1)) { h = IntPtr.Zero; throw new Win32Exception(); }
    }
    void Go(long at) { if (!Native.SetFilePointerEx(h, at, IntPtr.Zero, 0)) throw new Win32Exception(); }
    public void Write(long at, byte[] b)
    {
        int n;
        Go(at);
        if (!Native.WriteFile(h, b, b.Length, out n, IntPtr.Zero)) throw new Win32Exception();
        if (n != b.Length) throw new IOException("La memoria no acepta todos los datos.");
    }
    public void Check(long at, byte[] b, byte[] room)
    {
        int n;
        Go(at);
        if (!Native.ReadFile(h, room, b.Length, out n, IntPtr.Zero)) throw new Win32Exception();
        bool same = n == b.Length;
        for (int i = 0; same && i < n; i++) same = b[i] == room[i];
        if (!same) throw new IOException("Lo grabado no coincide con el original: la memoria puede estar defectuosa. Prueba con otra.");
    }
    public void Flush() { if (!Native.FlushFileBuffers(h)) throw new Win32Exception(); }
    public void Dispose() { if (h != IntPtr.Zero) { Native.CloseHandle(h); h = IntPtr.Zero; } }
}

/// One of the two images: "ORBUSB01", size, number of blocks, and each block with its place.
static class Images
{
    public const int Block = 1 << 20;
    public static readonly string[] Names = { "usb", "instalador" };

    static BinaryReader Open(int which, out long size, out int blocks)
    {
        Stream s = Assembly.GetExecutingAssembly().GetManifestResourceStream(Names[which]);
        if (s == null) throw new IOException("A este programa le falta la imagen de OrbytOS. Descárgalo otra vez.");
        var r = new BinaryReader(new GZipStream(s, CompressionMode.Decompress));
        if (new string(r.ReadChars(8)) != "ORBUSB01") throw new IOException("Este programa está dañado. Descárgalo otra vez.");
        size = r.ReadInt64();
        blocks = r.ReadInt32();
        return r;
    }
    public static long Size(int which) { long s; int n; using (Open(which, out s, out n)) return s; }

    static IEnumerable<KeyValuePair<long, byte[]>> Blocks(int which)
    {
        long size; int n;
        using (var r = Open(which, out size, out n))
            for (int i = 0; i < n; i++)
            {
                long at = r.ReadInt32() * (long)Block;
                byte[] b = r.ReadBytes(Block);
                if (b.Length != Block) throw new IOException("Este programa está dañado. Descárgalo otra vez.");
                yield return new KeyValuePair<long, byte[]>(at, b);
            }
    }

    /// `tell`: 0 to 1000, and whether it is already checking.
    public static void Write(int which, string path, Action<int, bool> tell)
    {
        long size; int total;
        using (Open(which, out size, out total)) { }
        byte[] first = null, room = new byte[Block];
        using (var t = new Target(path))
        {
            // Writing is the slow part: 3 of every 4 steps of the bar.
            int i = 0;
            foreach (var b in Blocks(which))
            {
                if (b.Key == 0) first = b.Value; else t.Write(b.Key, b.Value);
                tell(750 * ++i / total, false);
            }
            t.Flush();
            i = 0;
            foreach (var b in Blocks(which))
            {
                if (b.Key != 0) t.Check(b.Key, b.Value, room);
                tell(750 + 249 * ++i / total, true);
            }
            if (first == null) throw new IOException("Este programa está dañado. Descárgalo otra vez.");
            t.Write(0, first);
            t.Flush();
            t.Check(0, first, room);
        }
        tell(1000, true);
    }
}

sealed class Stick
{
    public int Number;
    public string Name, Id, Holds = "";
    public long Size;
    public bool Removable, ReadOnly;

    static ManagementScope Storage()
    {
        var s = new ManagementScope(@"\\.\root\Microsoft\Windows\Storage");
        s.Connect();
        return s;
    }
    static IEnumerable<ManagementObject> Ask(ManagementScope s, string q)
    {
        using (var a = new ManagementObjectSearcher(s, new ObjectQuery(q)))
            foreach (ManagementObject o in a.Get()) yield return o;
    }

    public static List<Stick> All()
    {
        var list = new List<Stick>();
        var s = Storage();
        foreach (var o in Ask(s, "SELECT * FROM MSFT_Disk WHERE BusType = 7"))
        {
            if (true.Equals(o["IsBoot"]) || true.Equals(o["IsSystem"])) continue;
            var d = new Stick();
            d.Number = Convert.ToInt32(o["Number"]);
            d.Name = ((o["FriendlyName"] as string) ?? "Memoria USB").Trim();
            d.Size = Convert.ToInt64(o["Size"]);
            d.ReadOnly = true.Equals(o["IsReadOnly"]);
            d.Id = o["UniqueId"] + "|" + o["SerialNumber"] + "|" + d.Size;
            if (d.Size == 0) continue; // a card reader with nothing inside
            foreach (var m in Ask(new ManagementScope(@"\\.\root\cimv2"), "SELECT MediaType FROM Win32_DiskDrive WHERE Index = " + d.Number))
                d.Removable = ((m["MediaType"] as string) ?? "").StartsWith("Removable");
            var holds = new List<string>();
            foreach (var p in Ask(s, "SELECT DriveLetter FROM MSFT_Partition WHERE DiskNumber = " + d.Number))
            {
                char c = Convert.ToChar(p["DriveLetter"]);
                if (c < 'A') continue;
                string label = "";
                try { label = new DriveInfo(c.ToString()).VolumeLabel; } catch (Exception) { }
                holds.Add((c + ": " + label).Trim());
            }
            d.Holds = string.Join(", ", holds.ToArray());
            list.Add(d);
        }
        list.Sort((a, b) => a.Number.CompareTo(b.Number));
        return list;
    }

    /// Erases its partitions, if it is still the same one.
    public string Clear()
    {
        var now = All().Find(d => d.Id == Id && d.Number == Number);
        if (now == null) throw new IOException("La memoria USB ha cambiado o se ha desconectado. No se ha borrado nada.");
        if (now.ReadOnly) throw new IOException("La memoria está protegida contra escritura. No se ha borrado nada.");
        foreach (var o in Ask(Storage(), "SELECT * FROM MSFT_Disk WHERE Number = " + Number))
        {
            if (Convert.ToInt32(o["PartitionStyle"]) == 0) continue;
            using (var p = o.GetMethodParameters("Clear"))
            {
                p["RemoveData"] = true;
                p["RemoveOEM"] = true;
                using (var r = o.InvokeMethod("Clear", p, null))
                {
                    uint e = Convert.ToUInt32(r["ReturnValue"]);
                    if (e != 0) throw new IOException("Windows no deja borrar la memoria (error " + e + "). Cierra los programas que la usen y prueba otra vez.");
                }
            }
        }
        return @"\\.\PhysicalDrive" + Number;
    }

    public void Refresh()
    {
        try { foreach (var o in Ask(Storage(), "SELECT * FROM MSFT_Disk WHERE Number = " + Number)) o.InvokeMethod("Refresh", null); }
        catch (Exception) { }
    }
    public string Room { get { return (Size / 1e9).ToString(Size < 10e9 ? "0.0" : "0") + " GB"; } }
}

/// Everything here is drawn by hand, with the look of OrbytOS.
static class Look
{
    public static float K = 1;
    public static readonly Color Back = Color.FromArgb(30, 30, 32), Box = Color.FromArgb(44, 44, 47), Edge = Color.FromArgb(66, 66, 70),
        Ink = Color.FromArgb(245, 245, 247), Soft = Color.FromArgb(168, 168, 174), Blue = Color.FromArgb(45, 132, 255),
        Red = Color.FromArgb(226, 60, 52), Green = Color.FromArgb(48, 200, 90), Amber = Color.FromArgb(255, 190, 70);
    public static int S(float v) { return (int)Math.Round(v * K); }
    public static Font F(float px, bool bold) { return new Font(bold ? "Segoe UI Semibold" : "Segoe UI", px * K, GraphicsUnit.Pixel); }
    public static GraphicsPath Round(RectangleF r, float d)
    {
        var p = new GraphicsPath(); d = Math.Min(d * 2, Math.Min(r.Width, r.Height));
        p.AddArc(r.X, r.Y, d, d, 180, 90); p.AddArc(r.Right - d, r.Y, d, d, 270, 90);
        p.AddArc(r.Right - d, r.Bottom - d, d, d, 0, 90); p.AddArc(r.X, r.Bottom - d, d, d, 90, 90);
        p.CloseFigure(); return p;
    }
    public static void Text(Graphics g, string t, Font f, Color c, Rectangle r, TextFormatFlags more)
    {
        TextRenderer.DrawText(g, t, f, r, c, TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | more);
    }
}

/// A button, or a card that can be chosen.
sealed class Piece : Control
{
    public string Title = "", Note = "", Side = "";
    public bool Card, On, Main;
    public Color Tint = Look.Blue;
    bool over;
    public Piece()
    {
        SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
        TabStop = true; Cursor = Cursors.Hand;
    }
    protected override void OnMouseEnter(EventArgs e) { over = true; Invalidate(); base.OnMouseEnter(e); }
    protected override void OnMouseLeave(EventArgs e) { over = false; Invalidate(); base.OnMouseLeave(e); }
    protected override void OnMouseDown(MouseEventArgs e) { Focus(); base.OnMouseDown(e); }
    protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
    protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
    protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }
    protected override void OnKeyDown(KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Enter || e.KeyCode == Keys.Space) { e.Handled = true; OnClick(EventArgs.Empty); }
        base.OnKeyDown(e);
    }
    protected override AccessibleObject CreateAccessibilityInstance()
    {
        AccessibleName = (Title + ". " + Note + " " + Side).Trim();
        AccessibleRole = Card ? AccessibleRole.RadioButton : AccessibleRole.PushButton;
        return base.CreateAccessibilityInstance();
    }
    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics; g.SmoothingMode = SmoothingMode.AntiAlias; g.Clear(Look.Back);
        var r = new RectangleF(1, 1, Width - 3, Height - 3);
        Color fill = Card ? Look.Box : Main ? Tint : Color.FromArgb(70, 70, 74);
        if (Card && On) fill = Color.FromArgb(30, 58, 104);
        if (!Enabled) fill = Look.Box; else if (over) fill = ControlPaint.Light(fill, 0.12f);
        using (var p = Look.Round(r, Look.S(Card ? 10 : 7)))
        {
            using (var b = new SolidBrush(fill)) g.FillPath(b, p);
            if (Card || Focused) using (var pen = new Pen(On ? Look.Blue : Focused ? Look.Ink : Look.Edge, On || Focused ? 2 : 1)) g.DrawPath(pen, p);
        }
        if (!Card)
        {
            using (var f = Look.F(14, true)) Look.Text(g, Title, f, Enabled ? Color.White : Look.Soft, ClientRectangle, TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
            return;
        }
        int d = Look.S(18), x = Look.S(16), y = (Height - d) / 2;
        using (var pen = new Pen(On ? Look.Blue : Look.Soft, Look.K * 1.6f)) g.DrawEllipse(pen, x, y, d, d);
        if (On) using (var b = new SolidBrush(Look.Blue)) g.FillEllipse(b, x + d * .25f, y + d * .25f, d * .5f, d * .5f);
        int left = Look.S(48), right = Side == "" ? 0 : Look.S(84);
        using (var f = Look.F(15, true)) Look.Text(g, Title, f, Look.Ink, new Rectangle(left, Look.S(10), Width - left - right - Look.S(12), Look.S(22)), TextFormatFlags.EndEllipsis);
        using (var f = Look.F(12.5f, false))
        {
            Look.Text(g, Note, f, Look.Soft, new Rectangle(left, Look.S(32), Width - left - right - Look.S(12), Height - Look.S(36)), TextFormatFlags.WordBreak | TextFormatFlags.EndEllipsis);
            if (Side != "") Look.Text(g, Side, f, Look.Ink, new Rectangle(Width - right - Look.S(14), 0, right, Height), TextFormatFlags.Right | TextFormatFlags.VerticalCenter);
        }
    }
}

sealed class Main : Form
{
    const string Need = "Conecta una memoria USB";
    readonly long[] sizes = { Images.Size(0), Images.Size(1) };
    readonly Bitmap logo;
    readonly Piece[] kinds = { new Piece(), new Piece() };
    readonly List<Piece> cards = new List<Piece>();
    List<Stick> sticks = new List<Stick>();
    readonly Piece go = new Piece(), back = new Piece(), bios = new Piece();
    readonly System.Windows.Forms.Timer tick = new System.Windows.Forms.Timer();
    int kind, page, amount;       // pages: 0 choose, 1 writing, 2 done, 3 it failed
    string chosen, trouble = "", seen = "";
    bool checking, looking, known, secure;

    public Main()
    {
        Text = "OrbytOS USB"; BackColor = Look.Back; ForeColor = Look.Ink;
        FormBorderStyle = FormBorderStyle.FixedSingle; MaximizeBox = false; StartPosition = FormStartPosition.CenterScreen;
        AutoScaleMode = AutoScaleMode.None; ClientSize = new Size(Look.S(600), Look.S(640)); DoubleBuffered = true;
        Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
        logo = new Bitmap(Assembly.GetExecutingAssembly().GetManifestResourceStream("logo"));
        kinds[0].Title = "OrbytOS en la memoria USB";
        kinds[0].Note = "Funciona desde la memoria y lo guarda todo en ella. No toca los discos del PC. Memoria de 8 GB o más.";
        kinds[1].Title = "Instalador para el disco de un PC";
        kinds[1].Note = "Instala OrbytOS en el disco que elijas y lo borra entero, también Windows. Memoria de 1 GB o más.";
        for (int i = 0; i < 2; i++)
        {
            int n = i; var c = kinds[i]; c.Card = true; c.On = i == 0;
            c.SetBounds(Look.S(28), Look.S(148 + 82 * i), Look.S(544), Look.S(74));
            c.Click += delegate { kind = n; kinds[0].On = n == 0; kinds[1].On = n == 1; Arrange(); };
            Controls.Add(c);
        }
        go.Main = true; go.SetBounds(Look.S(392), Look.S(580), Look.S(180), Look.S(38)); go.Click += delegate { Go(); };
        back.SetBounds(Look.S(238), Look.S(580), Look.S(144), Look.S(38)); back.Title = "Grabar otra"; back.Click += delegate { page = 0; Look_(); Arrange(); };
        bios.SetBounds(Look.S(28), Look.S(580), Look.S(200), Look.S(38)); bios.Title = "Entrar en la BIOS…"; bios.Click += delegate { Bios(); };
        Controls.Add(go); Controls.Add(back); Controls.Add(bios);
        try { secure = 1.Equals(Microsoft.Win32.Registry.GetValue(@"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\SecureBoot\State", "UEFISecureBootEnabled", 0)); } catch (Exception) { }
        tick.Interval = 2000; tick.Tick += delegate { if (page == 0) Look_(); };
        Arrange();
    }
    protected override void OnShown(EventArgs e) { base.OnShown(e); Look_(); tick.Start(); }

    /// Looks for sticks, without stopping the window.
    void Look_()
    {
        if (looking) return;
        looking = true;
        ThreadPool.QueueUserWorkItem(delegate
        {
            List<Stick> l = null; string bad = "";
            try { l = Stick.All(); } catch (Exception x) { bad = x.Message; }
            Tell(delegate { looking = false; known = true; seen = bad; if (l != null) sticks = l; if (page == 0) Arrange(); });
        });
    }
    void Tell(MethodInvoker f) { try { if (IsHandleCreated && !IsDisposed) BeginInvoke(f); } catch (InvalidOperationException) { } }

    bool Fits(Stick d) { return d.Size >= sizes[kind] && !d.ReadOnly; }

    public void Show_(List<Stick> l, int p, int how, string bad) { sticks = l; known = true; page = p; amount = how; trouble = bad; Arrange(); }

    void Arrange()
    {
        // The only stick there is comes chosen; a big external disk never does.
        var here = sticks.Find(d => d.Id == chosen);
        if (here == null || !Fits(here)) chosen = null;
        var good = sticks.FindAll(d => Fits(d));
        if (chosen == null && good.Count == 1 && sticks.Count == 1 && good[0].Removable) chosen = good[0].Id;
        int show = page == 0 ? Math.Min(sticks.Count, 3) : 0;
        if (page == 0) for (int i = 0; i < sticks.Count; i++) if (sticks[i].Id == chosen && i >= show) { var d = sticks[i]; sticks.RemoveAt(i); sticks.Insert(0, d); }
        while (cards.Count < show)
        {
            var c = new Piece(); int n = cards.Count; c.Card = true;
            c.SetBounds(Look.S(28), Look.S(358 + 66 * n), Look.S(544), Look.S(60));
            c.Click += delegate { if (n < sticks.Count && Fits(sticks[n])) { chosen = sticks[n].Id; Arrange(); } };
            cards.Add(c); Controls.Add(c);
        }
        for (int i = 0; i < cards.Count; i++)
        {
            var c = cards[i]; c.Visible = i < show;
            if (i >= show) continue;
            var d = sticks[i];
            c.Title = d.Name; c.Side = d.Room; c.On = d.Id == chosen; c.Enabled = Fits(d);
            c.Note = d.ReadOnly ? "Protegida contra escritura" : d.Size < sizes[kind] ? "Demasiado pequeña" :
                (d.Removable ? "Se borrará todo" : "Disco externo: se borrará todo") + (d.Holds == "" ? "" : " · " + d.Holds);
            c.Invalidate();
        }
        foreach (var c in kinds) { c.Visible = page == 0; c.Invalidate(); }
        go.Visible = page != 1; go.Enabled = page != 0 || chosen != null;
        go.Title = page == 0 ? "Borrar y grabar" : page == 2 ? "Cerrar" : "Volver a intentar"; go.Tint = page == 0 ? Look.Red : Look.Blue;
        back.Visible = page == 2;
        bios.Visible = page == 2;
        go.Invalidate(); back.Invalidate(); Invalidate();
    }

    void Go()
    {
        if (page == 2) { Close(); return; }
        if (page == 3) { page = 0; Look_(); Arrange(); return; }
        var d = sticks.Find(x => x.Id == chosen);
        if (d == null) return;
        string ask = "Se borrará TODO lo que hay en:\n\n" + d.Name + " (" + d.Room + ")" + (d.Holds == "" ? "" : "\n" + d.Holds)
            + (d.Removable ? "" : "\n\nOJO: es un disco externo, no una memoria USB.") + "\n\nNo se puede deshacer. ¿Quieres continuar?";
        if (MessageBox.Show(this, ask, "Borrar y grabar", MessageBoxButtons.YesNo, MessageBoxIcon.Warning, MessageBoxDefaultButton.Button2) != DialogResult.Yes) return;
        page = 1; amount = 0; checking = false; Arrange();
        int which = kind;
        var t = new Thread(delegate()
        {
            string bad = "";
            Native.SetThreadExecutionState(0x80000001); // the PC does not go to sleep meanwhile
            try
            {
                Images.Write(which, d.Clear(), delegate(int a, bool c) { Tell(delegate { amount = a; checking = c; Invalidate(); }); });
                d.Refresh();
            }
            catch (Exception x) { bad = Why(x); }
            Tell(delegate { page = bad == "" ? 2 : 3; trouble = bad; Arrange(); });
        });
        t.IsBackground = true; t.Start();
    }

    public static string Why(Exception x)
    {
        var w = x as Win32Exception;
        if (w == null) return x.Message;
        switch (w.NativeErrorCode)
        {
            case 5: return "Windows no deja escribir en la memoria. Cierra los programas que la usen (y el antivirus, si la bloquea), desconéctala, conéctala y prueba otra vez.";
            case 19: return "La memoria está protegida contra escritura.";
            case 2: case 21: case 55: case 433: case 1167: return "La memoria USB se ha desconectado. Conéctala otra vez y vuelve a grabarla.";
            case 23: case 483: case 1117: return "La memoria USB da errores al leer o escribir: puede estar defectuosa. Prueba con otro puerto o con otra memoria.";
            default: return w.Message + " (error " + w.NativeErrorCode + ")";
        }
    }

    void Bios()
    {
        if (MessageBox.Show(this, "Este PC se reiniciará ahora y entrará en la BIOS. Guarda antes lo que tengas abierto.\n\n¿Reiniciar?", "Entrar en la BIOS",
            MessageBoxButtons.YesNo, MessageBoxIcon.Warning, MessageBoxDefaultButton.Button2) != DialogResult.Yes) return;
        var i = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "shutdown.exe"), "/r /fw /t 0");
        i.UseShellExecute = false; i.CreateNoWindow = true;
        using (var p = Process.Start(i)) { p.WaitForExit(8000); if (p.HasExited && p.ExitCode != 0) MessageBox.Show(this, "Este PC no permite entrar desde Windows. Reinícialo y pulsa F2 o Supr al encenderse.", "Entrar en la BIOS"); }
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        if (page == 1 && e.CloseReason == CloseReason.UserClosing)
        {
            e.Cancel = true;
            MessageBox.Show(this, "Espera a que termine: si se corta ahora, la memoria no arrancará.", "OrbytOS USB");
        }
        base.OnFormClosing(e);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics; g.SmoothingMode = SmoothingMode.AntiAlias; g.InterpolationMode = InterpolationMode.HighQualityBicubic;
        TextFormatFlags mid = TextFormatFlags.HorizontalCenter, wrap = TextFormatFlags.WordBreak;
        g.DrawImage(logo, new Rectangle(Look.S(28), Look.S(24), Look.S(64), Look.S(64)));
        using (Font big = Look.F(26, true), head = Look.F(14, true), body = Look.F(14, false), small = Look.F(12.5f, false))
        {
            Look.Text(g, "OrbytOS USB", big, Look.Ink, new Rectangle(Look.S(108), Look.S(24), Look.S(460), Look.S(38)), 0);
            Look.Text(g, "Graba OrbytOS en una memoria USB", body, Look.Soft, new Rectangle(Look.S(108), Look.S(62), Look.S(460), Look.S(24)), 0);
            if (page == 0)
            {
                Look.Text(g, "¿Qué quieres grabar?", head, Look.Ink, new Rectangle(Look.S(28), Look.S(118), Look.S(544), Look.S(24)), 0);
                Look.Text(g, "¿En qué memoria?", head, Look.Ink, new Rectangle(Look.S(28), Look.S(328), Look.S(544), Look.S(24)), 0);
                if (sticks.Count == 0)
                {
                    var r = new Rectangle(Look.S(28), Look.S(358), Look.S(544), Look.S(92));
                    using (var p = Look.Round(r, Look.S(10))) using (var b = new SolidBrush(Look.Box)) g.FillPath(b, p);
                    Look.Text(g, seen != "" ? "No se pueden ver los discos: " + seen : known ? Need : "Buscando…", body, Look.Soft, r, mid | TextFormatFlags.VerticalCenter | wrap);
                }
                else if (sticks.Count > 3)
                    Look.Text(g, "Hay más discos USB. Desconecta los que no uses.", small, Look.Amber, new Rectangle(Look.S(28), Look.S(556), Look.S(350), Look.S(20)), 0);
                Look.Text(g, "Los discos internos del PC no aparecen.", small, Look.Soft, new Rectangle(Look.S(28), Look.S(590), Look.S(350), Look.S(20)), 0);
            }
            else if (page == 1)
            {
                Look.Text(g, checking ? "Comprobando lo grabado…" : amount == 0 ? "Preparando la memoria…" : "Grabando OrbytOS…", big, Look.Ink, new Rectangle(0, Look.S(240), ClientSize.Width, Look.S(40)), mid);
                var r = new Rectangle(Look.S(80), Look.S(310), Look.S(440), Look.S(10));
                using (var p = Look.Round(r, r.Height)) using (var b = new SolidBrush(Look.Box)) g.FillPath(b, p);
                r.Width = Math.Max(r.Height, r.Width * amount / 1000);
                using (var p = Look.Round(r, r.Height)) using (var b = new SolidBrush(Look.Blue)) g.FillPath(b, p);
                Look.Text(g, amount / 10 + " %", body, Look.Soft, new Rectangle(0, Look.S(332), ClientSize.Width, Look.S(24)), mid);
                Look.Text(g, "No desconectes la memoria. Si Windows te ofrece formatearla, di que no.", body, Look.Soft, new Rectangle(0, Look.S(372), ClientSize.Width, Look.S(24)), mid);
            }
            else if (page == 2)
            {
                Mark(g, true);
                Look.Text(g, "Memoria lista", big, Look.Ink, new Rectangle(0, Look.S(196), ClientSize.Width, Look.S(40)), mid);
                Look.Text(g, "Si Windows te ofrece formatearla, di que no.", body, Look.Soft, new Rectangle(0, Look.S(236), ClientSize.Width, Look.S(24)), mid);
                string[] steps = {
                    "Entra en la BIOS del PC (F2 o Supr al encenderlo) y desactiva Secure Boot. Si no te deja, pon antes una contraseña de supervisor.",
                    "Reinicia con la memoria conectada y abre el menú de arranque: F12, F11, F9 o Esc, según la marca.",
                    "Elige la memoria USB." };
                int y = 284;
                for (int i = 0; i < steps.Length; i++, y += 56)
                {
                    using (var b = new SolidBrush(Look.Box)) g.FillEllipse(b, Look.S(40), Look.S(y), Look.S(28), Look.S(28));
                    Look.Text(g, (i + 1).ToString(), head, Look.Ink, new Rectangle(Look.S(40), Look.S(y), Look.S(28), Look.S(28)), mid | TextFormatFlags.VerticalCenter);
                    Look.Text(g, steps[i], body, Look.Ink, new Rectangle(Look.S(84), Look.S(y + 4), Look.S(480), Look.S(44)), wrap);
                }
                Look.Text(g, (secure ? "En este PC, Secure Boot está activado. " : "") + "Si usas BitLocker, ten a mano la clave de recuperación antes de cambiar la BIOS."
                    + (kind == 1 ? " Y recuerda: el instalador borra entero el disco que elijas." : ""),
                    small, Look.Amber, new Rectangle(Look.S(40), Look.S(464), Look.S(520), Look.S(80)), wrap);
            }
            else
            {
                Mark(g, false);
                Look.Text(g, "No se ha podido grabar", big, Look.Ink, new Rectangle(0, Look.S(196), ClientSize.Width, Look.S(40)), mid);
                Look.Text(g, trouble, body, Look.Soft, new Rectangle(Look.S(60), Look.S(250), Look.S(480), Look.S(160)), mid | wrap);
            }
        }
    }
    void Mark(Graphics g, bool good)
    {
        float x = ClientSize.Width / 2f, y = Look.S(152), k = Look.K;
        using (var b = new SolidBrush(good ? Look.Green : Look.Red)) g.FillEllipse(b, x - 30 * k, y - 30 * k, 60 * k, 60 * k);
        using (var p = new Pen(Color.White, 5 * k))
        {
            p.StartCap = p.EndCap = LineCap.Round; p.LineJoin = LineJoin.Round;
            if (good) g.DrawLines(p, new[] { new PointF(x - 13 * k, y + 1 * k), new PointF(x - 4 * k, y + 10 * k), new PointF(x + 14 * k, y - 10 * k) });
            else { g.DrawLine(p, x - 10 * k, y - 10 * k, x + 10 * k, y + 10 * k); g.DrawLine(p, x + 10 * k, y - 10 * k, x - 10 * k, y + 10 * k); }
        }
    }
}

static class Program
{
    [STAThread]
    static int Main(string[] a)
    {
        Application.EnableVisualStyles();
        using (var g = Graphics.FromHwnd(IntPtr.Zero)) Look.K = g.DpiX / 96f;
#if PRUEBA
        return Test(a);
#else
        bool alone;
        using (var m = new Mutex(true, "OrbytOS-USB", out alone))
        {
            if (!alone) { MessageBox.Show("OrbytOS USB ya está abierto.", "OrbytOS USB"); return 0; }
            try { Application.Run(new Main()); return 0; }
            catch (Exception x) { MessageBox.Show(x.Message, "OrbytOS USB", MessageBoxButtons.OK, MessageBoxIcon.Error); return 1; }
        }
#endif
    }

#if PRUEBA
    // archivo RUTA TIPO | lista REGISTRO | disco NUMERO SERIE TIPO REGISTRO | fotos CARPETA
    static int Test(string[] a)
    {
        string log = a[a.Length - 1];
        try
        {
            if (a[0] == "archivo") { Images.Write(int.Parse(a[2]), a[1], delegate { }); return 0; }
            if (a[0] == "lista") { using (var w = new StreamWriter(log)) foreach (var d in Stick.All()) w.WriteLine(d.Number + " | " + d.Name + " | " + d.Id + " | " + d.Room + " | extraible " + d.Removable + " | " + d.Holds); return 0; }
            if (a[0] == "disco")
            {
                var t = Stopwatch.StartNew(); var all = Stick.All();
                if (all.Count != 1 || all[0].Number != int.Parse(a[1]) || !all[0].Id.Contains(a[2])) throw new IOException("no es la memoria esperada");
                Images.Write(int.Parse(a[3]), all[0].Clear(), delegate { }); all[0].Refresh();
                File.WriteAllText(log, "bien en " + t.Elapsed.TotalSeconds.ToString("0") + " s"); return 0;
            }
            var one = new Stick { Number = 1, Name = "SanDisk Ultra", Id = "a", Size = 30765219840, Removable = true, Holds = "D: FOTOS" };
            var two = new Stick { Number = 2, Name = "WD Elements con un nombre muy largo para ver cómo se corta bien", Id = "b", Size = 1000170586112, Holds = "E: Copias, F:" };
            var tiny = new Stick { Number = 3, Name = "Kingston", Id = "c", Size = 4000000000, Removable = true };
            var f = new Main(); f.Opacity = 0; f.ShowInTaskbar = false; f.Show(); Application.DoEvents();
            var pages = new[] { new List<Stick>(), new List<Stick> { one }, new List<Stick> { one, two, tiny } };
            for (int i = 0; i < 6; i++)
            {
                f.Show_(i < 3 ? pages[i] : pages[1], i < 3 ? 0 : i - 2, 430, Main_Why()); Application.DoEvents();
                using (var b = new Bitmap(f.Width, f.Height)) { f.DrawToBitmap(b, new Rectangle(0, 0, b.Width, b.Height)); b.Save(Path.Combine(a[1], "app" + i + ".png")); }
            }
            return 0;
        }
        catch (Exception x) { File.WriteAllText(a[0] == "archivo" || a[0] == "fotos" ? "error.txt" : log, x.ToString()); return 3; }
    }
    static string Main_Why() { return global::Main.Why(new Win32Exception(5)); }
#endif
}
