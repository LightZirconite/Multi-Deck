using System.Runtime.InteropServices;

namespace MultiDeck;

internal enum TrayCommand
{
    None = 0,
    ToggleEnabled = 1,
    ToggleWindowScaling = 2,
    ToggleZoom = 3,
    ToggleCursor = 4,
    RunSetup = 5,
    OpenConfigFolder = 6,
    OpenLog = 7,
    RestoreCursors = 8,
    ToggleAutostart = 9,
    About = 10,
    Exit = 11,
    ReloadConfig = 12,
    ToggleDragPreview = 13,
}

/// <summary>
/// Notification-area presence and menu. Also the visible proof that the agent
/// is alive, which matters for something that changes system cursor state.
/// </summary>
internal sealed class TrayIcon : IDisposable
{
    public const uint CallbackMessage = Native.WM_APP + 1;

    private readonly IntPtr _hwnd;
    private readonly IntPtr _icon;
    private bool _added;

    public TrayIcon(IntPtr hwnd)
    {
        _hwnd = hwnd;
        _icon = IconFactory.CreateAppIcon();
    }

    public void Add(string tooltip)
    {
        var data = Build(tooltip);
        data.uFlags = Native.NIF_MESSAGE | Native.NIF_ICON | Native.NIF_TIP;
        _added = Native.Shell_NotifyIcon(Native.NIM_ADD, ref data);
        if (!_added) Log.Warn("Shell_NotifyIcon(NIM_ADD) failed; the tray icon is missing.");
    }

    /// <summary>Explorer restarts drop every tray icon; this puts ours back.</summary>
    public void Readd(string tooltip)
    {
        _added = false;
        Add(tooltip);
    }

    public void UpdateTooltip(string tooltip)
    {
        if (!_added) return;
        var data = Build(tooltip);
        data.uFlags = Native.NIF_TIP;
        Native.Shell_NotifyIcon(Native.NIM_MODIFY, ref data);
    }

    public void Notify(string title, string body, bool warning = false)
    {
        if (!_added) return;
        var data = Build("");
        data.uFlags = Native.NIF_INFO;
        data.szInfoTitle = title;
        data.szInfo = body;
        data.dwInfoFlags = warning ? Native.NIIF_WARNING : Native.NIIF_INFO;
        Native.Shell_NotifyIcon(Native.NIM_MODIFY, ref data);
    }

    private Native.NOTIFYICONDATA Build(string tooltip) => new()
    {
        cbSize = (uint)Marshal.SizeOf<Native.NOTIFYICONDATA>(),
        hWnd = _hwnd,
        uID = 1,
        uCallbackMessage = CallbackMessage,
        hIcon = _icon,
        szTip = tooltip.Length > 127 ? tooltip[..127] : tooltip,
        szInfo = "",
        szInfoTitle = "",
    };

    public TrayCommand ShowMenu(Engine engine)
    {
        var menu = Native.CreatePopupMenu();
        if (menu == IntPtr.Zero) return TrayCommand.None;

        try
        {
            var cfg = engine.Config;

            Native.AppendMenu(menu, Native.MF_STRING | Check(engine.Active && cfg.Enabled),
                (UIntPtr)TrayCommand.ToggleEnabled, Strings.MenuEnabled);
            Native.AppendMenu(menu, Native.MF_SEPARATOR, UIntPtr.Zero, null);

            Native.AppendMenu(menu, Native.MF_STRING | Check(cfg.WindowScaling.Enabled),
                (UIntPtr)TrayCommand.ToggleWindowScaling, Strings.MenuWindowScaling);
            Native.AppendMenu(menu,
                Native.MF_STRING | Check(cfg.WindowScaling.ShowDragPreview)
                    | (cfg.WindowScaling.Enabled ? 0 : Native.MF_GRAYED),
                (UIntPtr)TrayCommand.ToggleDragPreview, Strings.MenuDragPreview);
            Native.AppendMenu(menu, Native.MF_STRING | Check(cfg.Zoom.Enabled),
                (UIntPtr)TrayCommand.ToggleZoom, Strings.MenuZoom);
            Native.AppendMenu(menu, Native.MF_STRING | Check(cfg.Cursor.Enabled),
                (UIntPtr)TrayCommand.ToggleCursor, Strings.MenuCursor);

            Native.AppendMenu(menu, Native.MF_SEPARATOR, UIntPtr.Zero, null);
            Native.AppendMenu(menu, Native.MF_STRING | Check(Autostart.IsEnabled()),
                (UIntPtr)TrayCommand.ToggleAutostart, Strings.MenuAutostart);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.RunSetup, Strings.MenuSetup);

            Native.AppendMenu(menu, Native.MF_SEPARATOR, UIntPtr.Zero, null);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.RestoreCursors, Strings.MenuRestoreCursors);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.OpenConfigFolder, Strings.MenuOpenConfig);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.ReloadConfig, Strings.MenuReloadConfig);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.OpenLog, Strings.MenuOpenLog);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.About, Strings.MenuAbout);

            Native.AppendMenu(menu, Native.MF_SEPARATOR, UIntPtr.Zero, null);
            Native.AppendMenu(menu, Native.MF_STRING, (UIntPtr)TrayCommand.Exit, Strings.MenuExit);

            Native.GetCursorPos(out var pt);

            // Required so the menu dismisses when the user clicks elsewhere.
            Native.SetForegroundWindow(_hwnd);
            int cmd = Native.TrackPopupMenuEx(menu,
                Native.TPM_RIGHTBUTTON | Native.TPM_RETURNCMD | Native.TPM_BOTTOMALIGN,
                pt.X, pt.Y, _hwnd, IntPtr.Zero);
            Native.PostMessage(_hwnd, 0, IntPtr.Zero, IntPtr.Zero);

            return Enum.IsDefined(typeof(TrayCommand), cmd) ? (TrayCommand)cmd : TrayCommand.None;
        }
        finally
        {
            Native.DestroyMenu(menu);
        }
    }

    private static uint Check(bool on) => on ? Native.MF_CHECKED : Native.MF_UNCHECKED;

    public void Dispose()
    {
        if (_added)
        {
            var data = Build("");
            Native.Shell_NotifyIcon(Native.NIM_DELETE, ref data);
            _added = false;
        }
        if (_icon != IntPtr.Zero) Native.DestroyIcon(_icon);
    }
}

/// <summary>
/// Builds the application icon at runtime. Avoids shipping a binary resource
/// and keeps the repository fully text-based.
/// </summary>
internal static class IconFactory
{
    private const int Size = 32;

    public static IntPtr CreateAppIcon()
    {
        try
        {
            var pixels = new byte[Size * Size * 4];   // BGRA, top-down

            // Two overlapping screens of different sizes: the whole point of
            // the tool in one glyph.
            DrawRect(pixels, 1, 5, 21, 21, 0x6E, 0xA8, 0xFE, filled: false, thickness: 2);
            DrawRect(pixels, 12, 13, 30, 27, 0xFF, 0xC2, 0x66, filled: true, thickness: 2);

            var colorBits = GCHandle.Alloc(pixels, GCHandleType.Pinned);
            var maskBits = GCHandle.Alloc(new byte[Size * 4], GCHandleType.Pinned);
            try
            {
                var color = Native.CreateBitmap(Size, Size, 1, 32, colorBits.AddrOfPinnedObject());
                var mask = Native.CreateBitmap(Size, Size, 1, 1, maskBits.AddrOfPinnedObject());
                if (color == IntPtr.Zero || mask == IntPtr.Zero) return FallbackIcon();

                var info = new Native.ICONINFO
                {
                    fIcon = true,
                    xHotspot = 0,
                    yHotspot = 0,
                    hbmMask = mask,
                    hbmColor = color,
                };
                var icon = Native.CreateIconIndirect(ref info);
                Native.DeleteObject(color);
                Native.DeleteObject(mask);
                return icon != IntPtr.Zero ? icon : FallbackIcon();
            }
            finally
            {
                colorBits.Free();
                maskBits.Free();
            }
        }
        catch (Exception ex)
        {
            Log.Error("Icon generation failed; falling back to the system icon.", ex);
            return FallbackIcon();
        }
    }

    private static IntPtr FallbackIcon() =>
        Native.LoadImageById(IntPtr.Zero, (IntPtr)32512 /* IDI_APPLICATION */,
            Native.IMAGE_ICON, 0, 0, Native.LR_SHARED | Native.LR_DEFAULTSIZE);

    private static void DrawRect(byte[] p, int x0, int y0, int x1, int y1,
        byte r, byte g, byte b, bool filled, int thickness)
    {
        for (int y = y0; y <= y1; y++)
        {
            if (y < 0 || y >= Size) continue;
            for (int x = x0; x <= x1; x++)
            {
                if (x < 0 || x >= Size) continue;

                bool onBorder = x < x0 + thickness || x > x1 - thickness
                             || y < y0 + thickness || y > y1 - thickness;
                if (!filled && !onBorder) continue;

                byte alpha = onBorder ? (byte)255 : (byte)120;
                int i = (y * Size + x) * 4;
                p[i + 0] = b;
                p[i + 1] = g;
                p[i + 2] = r;
                p[i + 3] = alpha;
            }
        }
    }
}
