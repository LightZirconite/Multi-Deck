using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32;

namespace MultiDeck;

/// <summary>
/// One physical display, correlated across the three Windows identity spaces:
/// GDI device name, CCD device path, and the raw EDID blob in the driver store.
/// </summary>
internal sealed class MonitorInfo
{
    public IntPtr Handle;
    public string GdiName = "";        // \\.\DISPLAY2
    public string DevicePath = "";     // \\?\DISPLAY#ACR0DF0#5&...#{guid}
    public string HardwareId = "";     // ACR0DF0
    public string Serial = "";         // from EDID descriptor 0xFF, when present
    public string FriendlyName = "";   // EK271 G
    public Native.RECT Bounds;
    public Native.RECT Work;
    public bool IsPrimary;
    public double WidthMm;
    public double HeightMm;
    public uint EffectiveDpi = 96;

    public int PixelWidth => Bounds.Width;
    public int PixelHeight => Bounds.Height;

    /// <summary>Windows scale factor (1.00 = 100%).</summary>
    public double ScaleFactor => EffectiveDpi / 96.0;

    /// <summary>True physical pixel density, from EDID physical dimensions.</summary>
    public double Ppi => WidthMm > 1 ? PixelWidth / (WidthMm / 25.4) : 0;

    public double DiagonalInches =>
        WidthMm > 1 ? Math.Sqrt(WidthMm * WidthMm + HeightMm * HeightMm) / 25.4 : 0;

    /// <summary>
    /// Identity that survives reboots, dock cycles and display-index reshuffles.
    /// The EDID hardware id plus serial is the most stable pair Windows exposes.
    /// </summary>
    public string StableKey =>
        Serial.Length > 0 ? $"{HardwareId}#{Serial}" : $"{HardwareId}#{GdiName}";

    public string Describe()
    {
        var name = FriendlyName.Length > 0 ? FriendlyName : HardwareId;
        var size = DiagonalInches > 1 ? $"{DiagonalInches:F1}\"" : "?";
        var ppi = Ppi > 1 ? $"{Ppi:F1} PPI" : "PPI unknown";
        return $"{name} — {PixelWidth}x{PixelHeight}, {size}, {ppi}, {ScaleFactor * 100:F0}%"
             + (IsPrimary ? " [primary]" : "");
    }
}

internal static class Displays
{
    // ------------------------------------------------------------------ CCD

    [StructLayout(LayoutKind.Sequential)]
    private struct LUID { public uint Low; public int High; }

    [StructLayout(LayoutKind.Sequential)]
    private struct PATH_SOURCE_INFO { public LUID adapterId; public uint id; public uint modeIdx; public uint statusFlags; }

    [StructLayout(LayoutKind.Sequential)]
    private struct PATH_TARGET_INFO
    {
        public LUID adapterId; public uint id; public uint modeIdx;
        public uint outputTechnology; public uint rotation; public uint scaling;
        public uint refreshNum; public uint refreshDen;
        public uint scanLineOrdering; public int targetAvailable; public uint statusFlags;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PATH_INFO { public PATH_SOURCE_INFO source; public PATH_TARGET_INFO target; public uint flags; }

    [StructLayout(LayoutKind.Sequential)]
    private struct MODE_INFO_BLOB
    {
        public uint infoType; public uint id; public LUID adapterId;
        public ulong a0, a1, a2, a3, a4, a5;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct DEVICE_INFO_HEADER { public int type; public uint size; public LUID adapterId; public uint id; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct TARGET_DEVICE_NAME
    {
        public DEVICE_INFO_HEADER header;
        public uint flags; public uint outputTechnology;
        public ushort edidManufactureId; public ushort edidProductCodeId; public uint connectorInstance;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string friendlyName;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string devicePath;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct SOURCE_DEVICE_NAME
    {
        public DEVICE_INFO_HEADER header;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string gdiName;
    }

    [DllImport("user32.dll")]
    private static extern int GetDisplayConfigBufferSizes(uint flags, out uint numPaths, out uint numModes);

    [DllImport("user32.dll")]
    private static extern int QueryDisplayConfig(uint flags, ref uint numPaths, [Out] PATH_INFO[] paths,
        ref uint numModes, [Out] MODE_INFO_BLOB[] modes, IntPtr topology);

    [DllImport("user32.dll")]
    private static extern int DisplayConfigGetDeviceInfo(ref TARGET_DEVICE_NAME packet);

    [DllImport("user32.dll")]
    private static extern int DisplayConfigGetDeviceInfo(ref SOURCE_DEVICE_NAME packet);

    [DllImport("shcore.dll")]
    private static extern int GetDpiForMonitor(IntPtr monitor, int type, out uint dpiX, out uint dpiY);

    private const uint QDC_ONLY_ACTIVE_PATHS = 0x2;

    // -------------------------------------------------------------- discovery

    /// <summary>
    /// Enumerates every active display and fills in physical dimensions.
    /// Returns an empty list rather than throwing: display enumeration races
    /// with hot-plug events and must degrade gracefully.
    /// </summary>
    public static List<MonitorInfo> Enumerate()
    {
        var result = new List<MonitorInfo>();
        try
        {
            var byGdiName = QueryDevicePaths();

            var handles = new List<(IntPtr h, Native.RECT r)>();
            Native.MonitorEnumProc cb = (IntPtr h, IntPtr hdc, ref Native.RECT r, IntPtr d) =>
            {
                handles.Add((h, r));
                return true;
            };
            Native.EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, cb, IntPtr.Zero);
            GC.KeepAlive(cb);

            foreach (var (h, _) in handles)
            {
                var mi = new Native.MONITORINFOEX { cbSize = Marshal.SizeOf<Native.MONITORINFOEX>() };
                if (!Native.GetMonitorInfo(h, ref mi)) continue;

                var m = new MonitorInfo
                {
                    Handle = h,
                    GdiName = mi.szDevice ?? "",
                    Bounds = mi.rcMonitor,
                    Work = mi.rcWork,
                    IsPrimary = (mi.dwFlags & Native.MONITORINFOF_PRIMARY) != 0,
                };

                if (byGdiName.TryGetValue(m.GdiName, out var ident))
                {
                    m.DevicePath = ident.devicePath;
                    m.FriendlyName = ident.friendlyName;
                    m.HardwareId = ExtractHardwareId(ident.devicePath);
                }

                if (GetDpiForMonitor(h, 0 /* MDT_EFFECTIVE_DPI */, out var dx, out _) == 0)
                    m.EffectiveDpi = dx;

                ApplyEdid(m);
                result.Add(m);
            }
        }
        catch (Exception ex)
        {
            Log.Error("Display enumeration failed.", ex);
        }

        // Deterministic ordering keeps logs and the wizard readable.
        result.Sort((a, b) => a.Bounds.Left != b.Bounds.Left
            ? a.Bounds.Left.CompareTo(b.Bounds.Left)
            : a.Bounds.Top.CompareTo(b.Bounds.Top));
        return result;
    }

    private static Dictionary<string, (string devicePath, string friendlyName)> QueryDevicePaths()
    {
        var map = new Dictionary<string, (string, string)>(StringComparer.OrdinalIgnoreCase);
        if (GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, out var np, out var nm) != 0) return map;
        var paths = new PATH_INFO[np];
        var modes = new MODE_INFO_BLOB[nm];
        if (QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, ref np, paths, ref nm, modes, IntPtr.Zero) != 0) return map;

        for (int i = 0; i < np; i++)
        {
            var tn = new TARGET_DEVICE_NAME();
            tn.header.type = 2; // GET_TARGET_NAME
            tn.header.size = (uint)Marshal.SizeOf<TARGET_DEVICE_NAME>();
            tn.header.adapterId = paths[i].target.adapterId;
            tn.header.id = paths[i].target.id;
            if (DisplayConfigGetDeviceInfo(ref tn) != 0) continue;

            var sn = new SOURCE_DEVICE_NAME();
            sn.header.type = 1; // GET_SOURCE_NAME
            sn.header.size = (uint)Marshal.SizeOf<SOURCE_DEVICE_NAME>();
            sn.header.adapterId = paths[i].source.adapterId;
            sn.header.id = paths[i].source.id;
            if (DisplayConfigGetDeviceInfo(ref sn) != 0) continue;

            map[sn.gdiName ?? ""] = (tn.devicePath ?? "", tn.friendlyName ?? "");
        }
        return map;
    }

    /// <summary>
    /// \\?\DISPLAY#ACR0DF0#5&amp;87bcb79&amp;0&amp;UID257#{guid} -> ACR0DF0
    ///
    /// The segment right after the enumerator is the EDID hardware id. The one
    /// after that encodes the adapter enumeration and changes when the graphics
    /// driver is reinstalled, so it must not end up in a persisted key.
    /// </summary>
    private static string ExtractHardwareId(string devicePath)
    {
        if (string.IsNullOrEmpty(devicePath)) return "";
        var parts = devicePath.Split('#', StringSplitOptions.RemoveEmptyEntries);
        for (int i = 0; i < parts.Length - 1; i++)
        {
            if (parts[i].EndsWith("DISPLAY", StringComparison.OrdinalIgnoreCase))
                return parts[i + 1];
        }
        return parts.Length >= 2 ? parts[1] : "";
    }

    // ------------------------------------------------------------------ EDID

    /// <summary>
    /// Reads the panel's real physical dimensions from its EDID.
    /// This is what makes Multi-Deck hardware-agnostic: no monitor model is
    /// ever hard-coded, the correction ratio is derived from the panels
    /// themselves.
    /// </summary>
    private static void ApplyEdid(MonitorInfo m)
    {
        var edid = ReadEdid(m.DevicePath);
        if (edid is null || edid.Length < 128) return;

        // Coarse but dependable: the basic block always carries centimetres.
        double coarseW = edid[21] * 10.0;
        double coarseH = edid[22] * 10.0;

        // The first descriptor is only a detailed timing descriptor when its
        // pixel clock is non-zero; otherwise it is a monitor descriptor and
        // bytes 66-68 are not dimensions at all. The Steam Deck's internal
        // panel is one of the displays that gets this wrong if unchecked.
        double fineW = 0, fineH = 0;
        bool isDetailedTiming = (edid[54] | (edid[55] << 8)) != 0;
        if (isDetailedTiming)
        {
            fineW = edid[66] | ((edid[68] & 0xF0) << 4);
            fineH = edid[67] | ((edid[68] & 0x0F) << 8);
        }

        // Trust the millimetre values only when they corroborate the coarse
        // ones. Disagreement means we misread the descriptor.
        bool fineIsPlausible =
            fineW > 0 && fineH > 0 &&
            (coarseW <= 0 || Math.Abs(fineW - coarseW) <= Math.Max(10.0, coarseW * 0.15)) &&
            (coarseH <= 0 || Math.Abs(fineH - coarseH) <= Math.Max(10.0, coarseH * 0.15));

        if (fineIsPlausible) { m.WidthMm = fineW; m.HeightMm = fineH; }
        else if (coarseW > 0 && coarseH > 0) { m.WidthMm = coarseW; m.HeightMm = coarseH; }

        // A panel reporting a diagonal outside this range is reporting nonsense.
        // Zeroing the dimensions makes RelativeScale() fall back to 1.0, which
        // is the only honest answer when the density is unknown.
        double diagonal = Math.Sqrt(m.WidthMm * m.WidthMm + m.HeightMm * m.HeightMm) / 25.4;
        if (diagonal < 3.0 || diagonal > 120.0)
        {
            Log.Warn($"Implausible EDID dimensions for {m.FriendlyName} " +
                     $"({m.WidthMm:F0}x{m.HeightMm:F0} mm, {diagonal:F1}\"); density will be treated as unknown.");
            m.WidthMm = 0;
            m.HeightMm = 0;
        }

        // A rotated panel reports its dimensions in the panel's own orientation,
        // while Bounds is in desktop orientation. Match them up or the density
        // comes out transposed.
        if (m.WidthMm > 0 && m.PixelWidth > 0 && m.PixelHeight > 0)
        {
            bool desktopIsLandscape = m.PixelWidth >= m.PixelHeight;
            bool panelIsLandscape = m.WidthMm >= m.HeightMm;
            if (desktopIsLandscape != panelIsLandscape)
                (m.WidthMm, m.HeightMm) = (m.HeightMm, m.WidthMm);
        }

        m.Serial = ReadEdidSerial(edid);
    }

    /// <summary>Descriptor tag 0xFF holds the ASCII serial number, when present.</summary>
    private static string ReadEdidSerial(byte[] edid)
    {
        for (int off = 54; off + 18 <= 128; off += 18)
        {
            if (edid[off] != 0 || edid[off + 1] != 0 || edid[off + 2] != 0) continue;
            if (edid[off + 3] != 0xFF) continue;
            var sb = new StringBuilder(13);
            for (int i = 5; i < 18; i++)
            {
                byte b = edid[off + i];
                if (b == 0x0A || b == 0) break;
                if (b >= 0x20 && b < 0x7F) sb.Append((char)b);
            }
            return sb.ToString().Trim();
        }
        // Fall back to the 32-bit serial in the basic block.
        uint serial = (uint)(edid[12] | (edid[13] << 8) | (edid[14] << 16) | (edid[15] << 24));
        return serial != 0 ? serial.ToString("X8") : "";
    }

    private static byte[]? ReadEdid(string devicePath)
    {
        // \\?\DISPLAY#ACR0DF0#5&87bcb79&0&UID257#{guid}
        //   -> SYSTEM\CurrentControlSet\Enum\DISPLAY\ACR0DF0\5&87bcb79&0&UID257
        if (string.IsNullOrEmpty(devicePath)) return null;
        try
        {
            var trimmed = devicePath.StartsWith(@"\\?\", StringComparison.Ordinal)
                ? devicePath[4..]
                : devicePath;

            int guidStart = trimmed.IndexOf("#{", StringComparison.Ordinal);
            if (guidStart > 0) trimmed = trimmed[..guidStart];

            var instanceId = trimmed.Replace('#', '\\');
            var keyPath = $@"SYSTEM\CurrentControlSet\Enum\{instanceId}\Device Parameters";

            using var key = Registry.LocalMachine.OpenSubKey(keyPath);
            return key?.GetValue("EDID") as byte[];
        }
        catch (Exception ex)
        {
            Log.Debug($"EDID unavailable for {devicePath}: {ex.Message}");
            return null;
        }
    }

    // ------------------------------------------------------------- geometry

    public static MonitorInfo? FromPoint(List<MonitorInfo> monitors, Native.POINT pt)
    {
        var h = Native.MonitorFromPoint(pt, Native.MONITOR_DEFAULTTONULL);
        if (h == IntPtr.Zero) return null;
        return monitors.FirstOrDefault(m => m.Handle == h);
    }

    public static MonitorInfo? FromWindow(List<MonitorInfo> monitors, IntPtr hwnd)
    {
        var h = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONULL);
        if (h == IntPtr.Zero) return null;
        return monitors.FirstOrDefault(m => m.Handle == h);
    }
}
