using System.Runtime.InteropServices;

namespace MultiDeck;

/// <summary>
/// A translucent outline showing where and at what size a window will land
/// once the mouse button is released.
///
/// This exists because the window itself cannot be corrected mid-drag: Windows
/// runs a modal move loop that reapplies the size captured when the drag began,
/// so any SetWindowPos issued during a drag is silently overwritten. An overlay
/// does not fight that loop, and gives back the thing the resize would have
/// provided — being able to see the destination size while still positioning.
/// </summary>
internal sealed class DragPreview : IDisposable
{
    private const string WindowClass = "MultiDeckDragPreview";
    private const int BorderThickness = 4;

    // COLORREF is 0x00BBGGRR, not RGB.
    private const uint AccentColor = 0x00FEA86E;   // a light blue

    private static DragPreview? _instance;

    private IntPtr _hwnd;
    private IntPtr _brush;
    private Native.WndProc? _wndProc;
    private Native.RECT _current;
    private bool _visible;
    private bool _classRegistered;
    private bool _broken;

    public bool IsVisible => _visible;

    /// <summary>Positions and shows the outline. Creates the window on first use.</summary>
    public void Show(Native.RECT rect, byte alpha)
    {
        if (_broken) return;
        if (!EnsureWindow()) return;

        int w = Math.Max(rect.Width, BorderThickness * 3);
        int h = Math.Max(rect.Height, BorderThickness * 3);

        bool geometryChanged = rect.Left != _current.Left || rect.Top != _current.Top
                            || w != _current.Width || h != _current.Height;

        if (geometryChanged)
        {
            Native.SetWindowPos(_hwnd, Native.HWND_TOPMOST, rect.Left, rect.Top, w, h,
                Native.SWP_NOACTIVATE);
            ApplyFrameRegion(w, h);
            Native.InvalidateRect(_hwnd, IntPtr.Zero, true);
            _current = new Native.RECT { Left = rect.Left, Top = rect.Top, Right = rect.Left + w, Bottom = rect.Top + h };
        }

        Native.SetLayeredWindowAttributes(_hwnd, 0, alpha, Native.LWA_ALPHA);

        if (!_visible)
        {
            Native.ShowWindow(_hwnd, Native.SW_SHOWNOACTIVATE);
            _visible = true;
        }
    }

    public void Hide()
    {
        if (_hwnd == IntPtr.Zero || !_visible) return;
        Native.ShowWindow(_hwnd, Native.SW_HIDE);
        _visible = false;
        _current = default;
    }

    /// <summary>
    /// Clips the window to a hollow frame, so only the outline is painted and
    /// the content underneath stays fully visible.
    /// </summary>
    private void ApplyFrameRegion(int w, int h)
    {
        var outer = Native.CreateRectRgn(0, 0, w, h);
        var inner = Native.CreateRectRgn(BorderThickness, BorderThickness, w - BorderThickness, h - BorderThickness);
        if (outer == IntPtr.Zero || inner == IntPtr.Zero)
        {
            if (outer != IntPtr.Zero) Native.DeleteObject(outer);
            if (inner != IntPtr.Zero) Native.DeleteObject(inner);
            return;
        }

        Native.CombineRgn(outer, outer, inner, Native.RGN_DIFF);
        Native.DeleteObject(inner);

        // SetWindowRgn takes ownership of the region on success; on failure we
        // still own it and must release it.
        if (Native.SetWindowRgn(_hwnd, outer, false) == 0) Native.DeleteObject(outer);
    }

    private bool EnsureWindow()
    {
        if (_hwnd != IntPtr.Zero) return true;

        try
        {
            _instance = this;
            _wndProc = StaticWndProc;
            var module = Native.GetModuleHandle(null);

            if (!_classRegistered)
            {
                var cls = new Native.WNDCLASSEX
                {
                    cbSize = (uint)Marshal.SizeOf<Native.WNDCLASSEX>(),
                    lpfnWndProc = Marshal.GetFunctionPointerForDelegate(_wndProc),
                    hInstance = module,
                    lpszClassName = Marshal.StringToHGlobalUni(WindowClass),
                };
                if (Native.RegisterClassEx(ref cls) == 0)
                {
                    int err = Marshal.GetLastWin32Error();
                    if (err != 1410 /* ERROR_CLASS_ALREADY_EXISTS */)
                    {
                        Log.Error($"Drag preview class registration failed ({err}); the overlay is disabled.");
                        _broken = true;
                        return false;
                    }
                }
                _classRegistered = true;
            }

            _hwnd = Native.CreateWindowEx(
                Native.WS_EX_LAYERED | Native.WS_EX_TRANSPARENT | Native.WS_EX_TOPMOST
                    | (uint)Native.WS_EX_TOOLWINDOW | (uint)Native.WS_EX_NOACTIVATE,
                WindowClass, "", Native.WS_POPUP,
                0, 0, 0, 0, IntPtr.Zero, IntPtr.Zero, module, IntPtr.Zero);

            if (_hwnd == IntPtr.Zero)
            {
                Log.Error($"Drag preview window creation failed ({Marshal.GetLastWin32Error()}); the overlay is disabled.");
                _broken = true;
                return false;
            }

            _brush = Native.CreateSolidBrush(AccentColor);
            return true;
        }
        catch (Exception ex)
        {
            Log.Error("Drag preview could not be created; the overlay is disabled.", ex);
            _broken = true;
            return false;
        }
    }

    private static IntPtr StaticWndProc(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
    {
        var self = _instance;
        if (self is not null && msg == Native.WM_PAINT)
        {
            var hdc = Native.BeginPaint(hwnd, out var ps);
            if (hdc != IntPtr.Zero)
            {
                if (Native.GetClientRect(hwnd, out var client) && self._brush != IntPtr.Zero)
                    Native.FillRect(hdc, ref client, self._brush);
                Native.EndPaint(hwnd, ref ps);
            }
            return IntPtr.Zero;
        }
        return Native.DefWindowProc(hwnd, msg, wParam, lParam);
    }

    public void Dispose()
    {
        Hide();
        if (_hwnd != IntPtr.Zero) { Native.DestroyWindow(_hwnd); _hwnd = IntPtr.Zero; }
        if (_brush != IntPtr.Zero) { Native.DeleteObject(_brush); _brush = IntPtr.Zero; }
        _wndProc = null;
        if (ReferenceEquals(_instance, this)) _instance = null;
    }
}
