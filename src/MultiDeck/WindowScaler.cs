using System.Diagnostics;
using System.Text;

namespace MultiDeck;

internal readonly record struct Transition(
    IntPtr Window,
    MonitorInfo From,
    MonitorInfo To,
    double Factor,
    string ProcessName);

/// <summary>
/// Resizes a window when it crosses to a display of a different pixel density,
/// so it keeps the same apparent physical size.
///
/// The correction is measured, not assumed. We record the window rectangle
/// before the move and read it again after: Windows may already have rescaled
/// it (per-monitor-aware apps under mixed DPI) or left it untouched (everything
/// else). Dividing the desired ratio by the observed one handles both without
/// having to guess the application's DPI awareness mode.
/// </summary>
internal sealed class WindowScaler : IDisposable
{
    private sealed class Record
    {
        public IntPtr MonitorHandle;
        public Native.RECT Rect;
        public long LastActionTicks;
    }

    private readonly Engine _engine;
    private readonly Dictionary<IntPtr, Record> _known = new();
    private readonly Dictionary<IntPtr, long> _pending = new();
    private readonly Dictionary<uint, string> _processNames = new();
    private readonly DragPreview _preview = new();

    private IntPtr _hookMoveSize;
    private IntPtr _hookLocation;
    private IntPtr _hookDestroy;

    // Delegates must outlive the hooks; the GC has no idea Win32 holds them.
    private Native.WinEventProc? _moveSizeProc;
    private Native.WinEventProc? _locationProc;
    private Native.WinEventProc? _destroyProc;

    private IntPtr _dragging;
    private long _suppressUntilTicks;

    public event Action<Transition>? Transitioned;

    public WindowScaler(Engine engine) => _engine = engine;

    public void Start()
    {
        _moveSizeProc = OnMoveSize;
        _locationProc = OnLocationChange;
        _destroyProc = OnDestroy;

        _hookMoveSize = Native.SetWinEventHook(
            Native.EVENT_SYSTEM_MOVESIZESTART, Native.EVENT_SYSTEM_MOVESIZEEND,
            IntPtr.Zero, _moveSizeProc, 0, 0,
            Native.WINEVENT_OUTOFCONTEXT | Native.WINEVENT_SKIPOWNPROCESS);

        _hookLocation = Native.SetWinEventHook(
            Native.EVENT_OBJECT_LOCATIONCHANGE, Native.EVENT_OBJECT_LOCATIONCHANGE,
            IntPtr.Zero, _locationProc, 0, 0,
            Native.WINEVENT_OUTOFCONTEXT | Native.WINEVENT_SKIPOWNPROCESS);

        _hookDestroy = Native.SetWinEventHook(
            Native.EVENT_OBJECT_DESTROY, Native.EVENT_OBJECT_DESTROY,
            IntPtr.Zero, _destroyProc, 0, 0,
            Native.WINEVENT_OUTOFCONTEXT | Native.WINEVENT_SKIPOWNPROCESS);

        if (_hookMoveSize == IntPtr.Zero || _hookLocation == IntPtr.Zero)
            Log.Warn("One or more WinEvent hooks could not be installed; window scaling will be degraded.");
        else
            Log.Info("Window scaler started.");
    }

    public void Dispose()
    {
        if (_hookMoveSize != IntPtr.Zero) Native.UnhookWinEvent(_hookMoveSize);
        if (_hookLocation != IntPtr.Zero) Native.UnhookWinEvent(_hookLocation);
        if (_hookDestroy != IntPtr.Zero) Native.UnhookWinEvent(_hookDestroy);
        _hookMoveSize = _hookLocation = _hookDestroy = IntPtr.Zero;
        _moveSizeProc = _locationProc = _destroyProc = null;
        _preview.Dispose();
    }

    /// <summary>Forgets every tracked window. Called when the topology changes.</summary>
    public void Reset()
    {
        _known.Clear();
        _pending.Clear();
        _processNames.Clear();
        _dragging = IntPtr.Zero;
        _preview.Hide();
    }

    // ------------------------------------------------------------- callbacks

    private void OnMoveSize(IntPtr hook, uint ev, IntPtr hwnd, int idObject, int idChild, uint thread, uint time)
    {
        if (idObject != Native.OBJID_WINDOW || idChild != 0 || hwnd == IntPtr.Zero) return;
        try
        {
            if (ev == Native.EVENT_SYSTEM_MOVESIZESTART)
            {
                _dragging = hwnd;
                Remember(hwnd);
            }
            else
            {
                _dragging = IntPtr.Zero;
                _preview.Hide();
                _pending.Remove(hwnd);
                Evaluate(hwnd, anchorOnCursor: true);
            }
        }
        catch (Exception ex)
        {
            Log.Error("MoveSize handler failed.", ex);
        }
    }

    private void OnLocationChange(IntPtr hook, uint ev, IntPtr hwnd, int idObject, int idChild, uint thread, uint time)
    {
        // OBJID_CURSOR floods this hook; filtering first keeps the cost negligible.
        if (idObject != Native.OBJID_WINDOW || idChild != 0 || hwnd == IntPtr.Zero) return;
        if (Stopwatch.GetTimestamp() < _suppressUntilTicks) return;

        // Never act while the user is dragging. Windows runs a modal move loop
        // that reapplies the size it captured when the drag began, so any
        // SetWindowPos issued mid-drag is silently overwritten on the next
        // mouse move — measured: the correction is issued and logged, and the
        // window stays its original size both during and after the drag.
        // Correction therefore belongs at MOVESIZEEND, and only there.
        if (hwnd == _dragging) return;

        try
        {
            if (!_known.TryGetValue(hwnd, out var rec)) { Remember(hwnd); return; }

            var monitor = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONULL);
            if (monitor == IntPtr.Zero) return;

            if (monitor == rec.MonitorHandle)
            {
                // Still on the same display: keep the remembered rectangle
                // current. The next transition divides the desired ratio by the
                // observed one, and that arithmetic is only meaningful if the
                // "before" rectangle is genuinely the one from just before the
                // move. This also self-heals after an asynchronous SetWindowPos.
                if (Native.GetWindowRect(hwnd, out var live)) rec.Rect = live;
                return;
            }

            // Programmatic move (Win+Shift+Arrow, snapping, an app repositioning
            // itself). Let it settle before measuring, or we race the animation.
            var delay = Math.Max(0, _engine.Config.WindowScaling.SettleDelayMs);
            _pending[hwnd] = Stopwatch.GetTimestamp() + (long)(delay / 1000.0 * Stopwatch.Frequency);
        }
        catch (Exception ex)
        {
            Log.Error("LocationChange handler failed.", ex);
        }
    }

    private void OnDestroy(IntPtr hook, uint ev, IntPtr hwnd, int idObject, int idChild, uint thread, uint time)
    {
        if (idObject != Native.OBJID_WINDOW || idChild != 0) return;
        _known.Remove(hwnd);
        _pending.Remove(hwnd);
    }

    /// <summary>Called periodically by the host to flush settled programmatic moves.</summary>
    public void Tick()
    {
        UpdateDragPreview();

        if (_pending.Count == 0) return;
        var now = Stopwatch.GetTimestamp();
        List<IntPtr>? due = null;
        foreach (var kv in _pending)
            if (kv.Value <= now) (due ??= new List<IntPtr>()).Add(kv.Key);
        if (due is null) return;

        foreach (var hwnd in due)
        {
            _pending.Remove(hwnd);
            try { Evaluate(hwnd, anchorOnCursor: false); }
            catch (Exception ex) { Log.Error("Deferred evaluation failed.", ex); }
        }
    }

    /// <summary>
    /// While a window is being dragged onto a display of different density,
    /// outlines where it will land. The window itself cannot be corrected until
    /// the button is released — the modal move loop overwrites any mid-drag
    /// resize — so the outline is what makes accurate positioning possible.
    /// </summary>
    private void UpdateDragPreview()
    {
        var opts = _engine.Config.WindowScaling;

        if (_dragging == IntPtr.Zero || !opts.ShowDragPreview || !opts.Enabled
            || !_engine.Active || !_engine.Config.Enabled)
        {
            _preview.Hide();
            return;
        }

        try
        {
            var hwnd = _dragging;
            if (!_known.TryGetValue(hwnd, out var before)) { _preview.Hide(); return; }
            if (!Native.IsWindow(hwnd) || !Native.GetWindowRect(hwnd, out var after)) { _preview.Hide(); return; }

            var toHandle = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONULL);
            if (toHandle == IntPtr.Zero || toHandle == before.MonitorHandle) { _preview.Hide(); return; }

            var monitors = _engine.Monitors;
            var from = monitors.FirstOrDefault(m => m.Handle == before.MonitorHandle);
            var to = monitors.FirstOrDefault(m => m.Handle == toHandle);
            if (from is null || to is null || !_engine.NeedsCorrection(from, to)) { _preview.Hide(); return; }
            if (!IsRealAppWindow(hwnd, opts, GetProcessName(hwnd))) { _preview.Hide(); return; }
            if (!IsGeometryEligible(hwnd, after, to, opts)) { _preview.Hide(); return; }

            if (!TryComputePlacement(before.Rect, after, from, to, anchorOnCursor: true, opts,
                    out var target, out _, out _, out _))
            {
                _preview.Hide();
                return;
            }

            _preview.Show(target, (byte)Math.Clamp(opts.DragPreviewOpacity, 20, 255));
        }
        catch (Exception ex)
        {
            Log.Error("Drag preview update failed.", ex);
            _preview.Hide();
        }
    }

    // ---------------------------------------------------------------- engine

    private void Remember(IntPtr hwnd)
    {
        if (!Native.IsWindow(hwnd)) return;
        if (!Native.GetWindowRect(hwnd, out var rect)) return;
        var monitor = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONULL);
        if (monitor == IntPtr.Zero) return;

        if (_known.TryGetValue(hwnd, out var rec))
        {
            rec.MonitorHandle = monitor;
            rec.Rect = rect;
        }
        else
        {
            if (_known.Count > 512) PruneDeadWindows();
            _known[hwnd] = new Record { MonitorHandle = monitor, Rect = rect };
        }
    }

    private void PruneDeadWindows()
    {
        var dead = _known.Keys.Where(h => !Native.IsWindow(h)).ToList();
        foreach (var h in dead) _known.Remove(h);
    }

    private void Evaluate(IntPtr hwnd, bool anchorOnCursor)
    {
        if (!_engine.Active || !_engine.Config.Enabled) { Remember(hwnd); return; }

        var opts = _engine.Config.WindowScaling;
        if (!_known.TryGetValue(hwnd, out var before)) { Remember(hwnd); return; }
        if (!Native.IsWindow(hwnd)) { _known.Remove(hwnd); return; }
        if (!Native.GetWindowRect(hwnd, out var after)) return;

        var toHandle = Native.MonitorFromWindow(hwnd, Native.MONITOR_DEFAULTTONULL);
        if (toHandle == IntPtr.Zero || toHandle == before.MonitorHandle) { Remember(hwnd); return; }

        var monitors = _engine.Monitors;
        var from = monitors.FirstOrDefault(m => m.Handle == before.MonitorHandle);
        var to = monitors.FirstOrDefault(m => m.Handle == toHandle);
        if (from is null || to is null) { Remember(hwnd); return; }

        var processName = GetProcessName(hwnd);

        if (!_engine.NeedsCorrection(from, to)) { Remember(hwnd); return; }
        if (!IsRealAppWindow(hwnd, opts, processName)) { Remember(hwnd); return; }

        // Zoom and geometry are independent corrections and must not share a
        // veto. A maximized window keeps the size the display gives it, but its
        // *content* still needs zooming — that is precisely the case of a
        // maximized chat or browser window dragged to the other screen. Gating
        // the notification on geometry eligibility silently disabled zoom for
        // every maximized window.
        RaiseTransition(hwnd, from, to, processName);

        if (!opts.Enabled) { Remember(hwnd); return; }
        if (!IsGeometryEligible(hwnd, after, to, opts)) { Remember(hwnd); return; }

        // Debounce: a window bouncing between displays must not be resized twice
        // in a row before the application has repainted.
        var now = Stopwatch.GetTimestamp();
        var sinceLast = (now - before.LastActionTicks) / (double)Stopwatch.Frequency;
        if (before.LastActionTicks != 0 && sinceLast < 0.25) { Remember(hwnd); return; }

        if (!TryComputePlacement(before.Rect, after, from, to, anchorOnCursor, opts,
                out var target, out double desired, out double observed, out double correction))
        {
            Remember(hwnd);
            return;
        }

        int newW = target.Width, newH = target.Height, x = target.Left, y = target.Top;

        // Record the destination first: our own SetWindowPos will fire
        // LOCATIONCHANGE, and it must not look like a fresh transition.
        _suppressUntilTicks = now + (long)(0.30 * Stopwatch.Frequency);

        bool ok = Native.SetWindowPos(hwnd, IntPtr.Zero, x, y, newW, newH,
            Native.SWP_NOZORDER | Native.SWP_NOACTIVATE | Native.SWP_ASYNCWINDOWPOS);

        // SWP_ASYNCWINDOWPOS queues the change to the owning thread, so reading
        // the rectangle back right now would return the *old* geometry and
        // poison the next transition's "observed" ratio. Record what we asked
        // for; the same-monitor branch of OnLocationChange corrects it to the
        // real value as soon as the application has applied it.
        before.Rect = new Native.RECT { Left = x, Top = y, Right = x + newW, Bottom = y + newH };
        before.MonitorHandle = toHandle;
        before.LastActionTicks = now;

        Log.Info($"'{processName}' {from.FriendlyName} -> {to.FriendlyName}: " +
                 $"desired={desired:F3} observed={observed:F3} applied={correction:F3} " +
                 $"{after.Width}x{after.Height} -> {newW}x{newH}{(ok ? "" : " (SetWindowPos failed)")}");

        RaiseTransition(hwnd, from, to, processName);
    }

    private void RaiseTransition(IntPtr hwnd, MonitorInfo from, MonitorInfo to, string processName)
    {
        var handler = Transitioned;
        if (handler is null) return;
        handler(new Transition(hwnd, from, to, _engine.TransitionFactor(from, to), processName));
    }

    /// <summary>
    /// Works out where and at what size the window should end up. Shared by the
    /// real correction and by the drag preview, so the outline the user sees is
    /// computed by exactly the same code that will move the window.
    /// </summary>
    private bool TryComputePlacement(
        Native.RECT beforeRect, Native.RECT afterRect,
        MonitorInfo from, MonitorInfo to,
        bool anchorOnCursor, WindowScalingOptions opts,
        out Native.RECT target, out double desired, out double observed, out double correction)
    {
        target = default;

        desired = _engine.TransitionFactor(from, to);
        observed = beforeRect.Width > 0 ? afterRect.Width / (double)beforeRect.Width : 1.0;
        if (!double.IsFinite(observed) || observed <= 0.01) observed = 1.0;

        correction = desired / observed;
        if (!double.IsFinite(correction) || Math.Abs(correction - 1.0) <= 0.01) return false;

        int w = (int)Math.Round(afterRect.Width * correction);
        int h = (int)Math.Round(afterRect.Height * correction);

        // A correction that enlarges a window past the destination's work area
        // would push its controls off-screen. Preserving the aspect ratio while
        // fitting is strictly better than honouring an impossible size.
        FitToWorkArea(to, ref w, ref h);
        if (w < opts.MinWindowSize || h < opts.MinWindowSize) return false;

        var (x, y) = ComputeOrigin(afterRect, w, h, anchorOnCursor);
        ClampToWorkArea(to, w, h, ref x, ref y);

        target = new Native.RECT { Left = x, Top = y, Right = x + w, Bottom = y + h };
        return true;
    }

    /// <summary>
    /// Shrinks the target size, aspect ratio preserved, until it fits the
    /// destination work area. Only ever reduces.
    /// </summary>
    private static void FitToWorkArea(MonitorInfo destination, ref int w, ref int h)
    {
        var work = destination.Work;
        if (work.Width <= 0 || work.Height <= 0) return;
        if (w <= work.Width && h <= work.Height) return;

        double shrink = Math.Min(work.Width / (double)w, work.Height / (double)h);
        if (!double.IsFinite(shrink) || shrink <= 0 || shrink >= 1) return;

        w = Math.Max(1, (int)Math.Floor(w * shrink));
        h = Math.Max(1, (int)Math.Floor(h * shrink));
    }

    private static (int x, int y) ComputeOrigin(Native.RECT current, int newW, int newH,
        bool anchorOnCursor)
    {
        if (anchorOnCursor && Native.GetCursorPos(out var cursor)
            && current.Width > 0 && current.Height > 0)
        {
            // Keep the grab point under the pointer: the window shrinks around
            // the spot the user was actually holding.
            double relX = (cursor.X - current.Left) / (double)current.Width;
            double relY = (cursor.Y - current.Top) / (double)current.Height;
            relX = Math.Clamp(relX, 0, 1);
            relY = Math.Clamp(relY, 0, 1);
            return ((int)Math.Round(cursor.X - relX * newW),
                    (int)Math.Round(cursor.Y - relY * newH));
        }

        // Programmatic move: keep the window's centre where it landed.
        int centreX = current.Left + current.Width / 2;
        int centreY = current.Top + current.Height / 2;
        return (centreX - newW / 2, centreY - newH / 2);
    }

    private static void ClampToWorkArea(MonitorInfo destination, int w, int h, ref int x, ref int y)
    {
        var work = destination.Work;
        if (w <= work.Width) x = Math.Clamp(x, work.Left, work.Right - w);
        else x = work.Left;
        if (h <= work.Height) y = Math.Clamp(y, work.Top, work.Bottom - h);
        else y = work.Top;
    }

    /// <summary>
    /// Is this a genuine top-level application window the user is looking at?
    /// Decides whether a transition is worth reporting at all — including for
    /// zoom, which does not care about the window's geometry.
    /// </summary>
    private static bool IsRealAppWindow(IntPtr hwnd, WindowScalingOptions opts, string processName)
    {
        if (!Native.IsWindowVisible(hwnd) || Native.IsIconic(hwnd)) return false;
        if (Native.GetAncestor(hwnd, Native.GA_ROOT) != hwnd) return false;

        long style = Native.GetWindowLongPtr(hwnd, Native.GWL_STYLE).ToInt64();
        long exStyle = Native.GetWindowLongPtr(hwnd, Native.GWL_EXSTYLE).ToInt64();

        if ((style & Native.WS_CHILD) != 0) return false;
        if ((exStyle & Native.WS_EX_TOOLWINDOW) != 0) return false;

        // Cloaked windows are UWP shells kept alive but invisible.
        if (Native.DwmGetWindowAttribute(hwnd, Native.DWMWA_CLOAKED, out int cloaked, sizeof(int)) == 0
            && cloaked != 0) return false;

        foreach (var excluded in opts.ExcludedProcesses)
            if (string.Equals(excluded, processName, StringComparison.OrdinalIgnoreCase)) return false;

        return true;
    }

    /// <summary>
    /// Can this window's rectangle be changed meaningfully? Separate from
    /// <see cref="IsRealAppWindow"/> so that a window we must not resize can
    /// still have its content zoomed.
    /// </summary>
    private static bool IsGeometryEligible(IntPtr hwnd, Native.RECT rect,
        MonitorInfo destination, WindowScalingOptions opts)
    {
        if (opts.SkipMaximized && Native.IsZoomed(hwnd)) return false;

        long style = Native.GetWindowLongPtr(hwnd, Native.GWL_STYLE).ToInt64();
        if ((style & Native.WS_THICKFRAME) == 0) return false;      // not resizable

        if (rect.Width < opts.MinWindowSize || rect.Height < opts.MinWindowSize) return false;

        if (opts.SkipFullscreen)
        {
            var b = destination.Bounds;
            if (rect.Left <= b.Left && rect.Top <= b.Top && rect.Right >= b.Right && rect.Bottom >= b.Bottom)
                return false;
        }

        return true;
    }

    // ------------------------------------------------------------- processes

    public string GetProcessName(IntPtr hwnd)
    {
        Native.GetWindowThreadProcessId(hwnd, out uint pid);
        if (pid == 0) return "";
        if (_processNames.TryGetValue(pid, out var cached)) return cached;

        var name = "";
        var handle = Native.OpenProcess(Native.PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if (handle != IntPtr.Zero)
        {
            try
            {
                var buffer = new StringBuilder(512);
                uint size = (uint)buffer.Capacity;
                if (Native.QueryFullProcessImageName(handle, 0, buffer, ref size))
                    name = Path.GetFileNameWithoutExtension(buffer.ToString());
            }
            finally { Native.CloseHandle(handle); }
        }

        if (_processNames.Count > 256) _processNames.Clear();
        _processNames[pid] = name;
        return name;
    }
}
