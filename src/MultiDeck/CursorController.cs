using System.Diagnostics;
using Microsoft.Win32;

namespace MultiDeck;

/// <summary>
/// Keeps the mouse pointer the same apparent physical size across displays.
///
/// Windows clamps CursorBaseSize to 32 pixels — writing a smaller value is
/// accepted and then ignored, verified by reading back both SM_CXCURSOR and the
/// live cursor bitmap. The only route left is SetSystemCursor, which swaps the
/// system cursor set directly: no registry write, and no WM_SETTINGCHANGE
/// broadcast on every crossing, which would otherwise make every application
/// re-read its settings several times a minute.
/// </summary>
internal sealed class CursorController : IDisposable
{
    private static readonly (string RegistryName, uint Ocr)[] CursorMap =
    {
        ("Arrow",       Native.OCR_NORMAL),
        ("IBeam",       Native.OCR_IBEAM),
        ("Wait",        Native.OCR_WAIT),
        ("Crosshair",   Native.OCR_CROSS),
        ("UpArrow",     Native.OCR_UP),
        ("SizeNWSE",    Native.OCR_SIZENWSE),
        ("SizeNESW",    Native.OCR_SIZENESW),
        ("SizeWE",      Native.OCR_SIZEWE),
        ("SizeNS",      Native.OCR_SIZENS),
        ("SizeAll",     Native.OCR_SIZEALL),
        ("No",          Native.OCR_NO),
        ("Hand",        Native.OCR_HAND),
        ("AppStarting", Native.OCR_APPSTARTING),
        ("Help",        Native.OCR_HELP),
    };

    private readonly Engine _engine;

    /// <summary>Master handles per requested pixel size. Never passed to SetSystemCursor directly.</summary>
    private readonly Dictionary<int, Dictionary<uint, IntPtr>> _sets = new();

    private int _appliedSize;
    private IntPtr _lastMonitor;
    private long _pendingSinceTicks;
    private IntPtr _pendingMonitor;
    private long _lastPollTicks;

    public CursorController(Engine engine) => _engine = engine;

    public bool HasReplacedCursors => _appliedSize != 0;

    public void Tick()
    {
        var opts = _engine.Config.Cursor;
        if (!_engine.Active || !_engine.Config.Enabled || !opts.Enabled)
        {
            if (_appliedSize != 0) RestoreSystemCursors();
            return;
        }

        if (opts.PollMs > 0)
        {
            var elapsed = (Stopwatch.GetTimestamp() - _lastPollTicks) / (double)Stopwatch.Frequency * 1000.0;
            if (elapsed < opts.PollMs) return;
        }
        _lastPollTicks = Stopwatch.GetTimestamp();

        if (!Native.GetCursorPos(out var pt)) return;
        var handle = Native.MonitorFromPoint(pt, Native.MONITOR_DEFAULTTONULL);
        if (handle == IntPtr.Zero) return;

        if (handle == _lastMonitor) { _pendingMonitor = IntPtr.Zero; return; }

        // Debounce: sweeping the pointer across a display must not trigger a swap.
        var now = Stopwatch.GetTimestamp();
        if (handle != _pendingMonitor)
        {
            _pendingMonitor = handle;
            _pendingSinceTicks = now;
            return;
        }

        var heldMs = (now - _pendingSinceTicks) / (double)Stopwatch.Frequency * 1000.0;
        if (heldMs < Math.Max(0, opts.DebounceMs)) return;

        _pendingMonitor = IntPtr.Zero;
        _lastMonitor = handle;

        var monitor = _engine.Monitors.FirstOrDefault(m => m.Handle == handle);
        if (monitor is null) return;

        double ratio = _engine.IsManaged(monitor) ? _engine.RelativeScale(monitor) : 1.0;
        int baseSize = Math.Clamp(opts.BaseSize, 16, 128);
        int target = Math.Clamp((int)Math.Round(baseSize * ratio), 8, 256);

        // Round to an even size: odd cursor bitmaps scale badly.
        if (target % 2 != 0) target++;

        ApplySize(target, baseSize);
    }

    private void ApplySize(int size, int baseSize)
    {
        if (size == _appliedSize) return;

        if (size == baseSize && _appliedSize != 0)
        {
            // Back on the reference display: reload the pristine set from the
            // registry once, rather than keeping a stack of substitutions.
            RestoreSystemCursors();
            return;
        }
        if (size == baseSize) return;

        var set = GetOrLoadSet(size);
        if (set.Count == 0)
        {
            Log.Warn($"No cursor could be loaded at {size}px; leaving the pointer untouched.");
            return;
        }

        int applied = 0;
        foreach (var (ocr, master) in set)
        {
            // SetSystemCursor takes ownership and destroys the handle, so the
            // master must never be handed over directly.
            var copy = Native.CopyIcon(master);
            if (copy == IntPtr.Zero) continue;
            if (Native.SetSystemCursor(copy, ocr)) applied++;
            else Native.DestroyCursor(copy);
        }

        _appliedSize = size;
        Log.Info($"Cursor set switched to {size}px ({applied}/{set.Count} shapes).");
    }

    private Dictionary<uint, IntPtr> GetOrLoadSet(int size)
    {
        if (_sets.TryGetValue(size, out var cached)) return cached;

        var set = new Dictionary<uint, IntPtr>();
        using var key = Registry.CurrentUser.OpenSubKey(@"Control Panel\Cursors");

        foreach (var (name, ocr) in CursorMap)
        {
            IntPtr handle = IntPtr.Zero;

            var raw = key?.GetValue(name) as string;
            if (!string.IsNullOrWhiteSpace(raw))
            {
                var path = Environment.ExpandEnvironmentVariables(raw);
                if (File.Exists(path))
                    handle = Native.LoadImage(IntPtr.Zero, path, Native.IMAGE_CURSOR, size, size,
                        Native.LR_LOADFROMFILE | Native.LR_DEFAULTCOLOR);
            }

            // Empty registry value means "the built-in shape"; load it by id.
            if (handle == IntPtr.Zero)
                handle = Native.LoadImageById(IntPtr.Zero, (IntPtr)ocr, Native.IMAGE_CURSOR, size, size,
                    Native.LR_DEFAULTCOLOR);

            if (handle != IntPtr.Zero) set[ocr] = handle;
            else Log.Debug($"Cursor '{name}' could not be loaded at {size}px.");
        }

        _sets[size] = set;
        return set;
    }

    /// <summary>
    /// Reloads the user's real cursor set from the registry. This is the
    /// guaranteed-clean restore path, used on exit, on panic, and whenever the
    /// pointer returns to the reference display.
    /// </summary>
    public void RestoreSystemCursors()
    {
        if (Native.SystemParametersInfo(Native.SPI_SETCURSORS, 0, IntPtr.Zero, Native.SPIF_SENDCHANGE))
            Log.Info("System cursors restored.");
        else
            Log.Warn("SystemParametersInfo(SPI_SETCURSORS) failed; cursors may still be substituted.");
        _appliedSize = 0;
    }

    public void Reset()
    {
        _lastMonitor = IntPtr.Zero;
        _pendingMonitor = IntPtr.Zero;
    }

    public void Dispose()
    {
        if (_appliedSize != 0) RestoreSystemCursors();
        foreach (var set in _sets.Values)
            foreach (var h in set.Values)
                Native.DestroyCursor(h);
        _sets.Clear();
    }
}
