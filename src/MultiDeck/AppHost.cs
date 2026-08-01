using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

namespace MultiDeck;

/// <summary>
/// The resident agent: a hidden top-level window that owns the message loop,
/// the tray icon, the hooks and the recovery logic.
///
/// It has to be a real top-level window rather than a message-only one, because
/// WM_DISPLAYCHANGE and WM_SETTINGCHANGE are broadcasts and message-only windows
/// never receive broadcasts — which is exactly how a dock reconnect would be
/// missed.
/// </summary>
internal sealed class AppHost : IDisposable
{
    private const string WindowClass = "MultiDeckHostWindow";
    private const int PanicHotkeyId = 0xB0B0;
    private static readonly IntPtr TimerId = new(1);
    // Drives cursor polling and deferred window evaluation. Short enough that a
    // pointer crossing a display boundary is noticed almost immediately; the
    // work per tick is two syscalls and a dictionary lookup.
    private const uint TimerIntervalMs = 40;

    private static AppHost? _instance;

    private readonly Engine _engine;
    private readonly WindowScaler _scaler;
    private readonly ZoomController _zoom;
    private readonly CursorController _cursor;

    private IntPtr _hwnd;
    private TrayIcon? _tray;
    private Native.WndProc? _wndProc;
    private uint _taskbarCreatedMessage;
    private long _refreshDueTicks;
    private bool _hotkeyRegistered;
    private FileSystemWatcher? _configWatcher;
    private volatile bool _configDirty;
    private long _configReloadDueTicks;
    private long _suppressConfigWatchUntilTicks;

    public AppHost(Engine engine)
    {
        _engine = engine;
        _scaler = new WindowScaler(engine);
        _zoom = new ZoomController(engine);
        _cursor = new CursorController(engine);
        _scaler.Transitioned += _zoom.OnTransition;
    }

    public int Run()
    {
        _instance = this;

        if (!CreateHostWindow()) return 1;

        _taskbarCreatedMessage = Native.RegisterWindowMessage("TaskbarCreated");

        _tray = new TrayIcon(_hwnd);
        _tray.Add(Tooltip());

        RegisterPanicHotkey();
        Native.WTSRegisterSessionNotification(_hwnd, 0 /* NOTIFY_FOR_THIS_SESSION */);

        ReconcileTaskbarSetting();
        WatchConfigFile();

        _scaler.Start();
        Native.SetTimer(_hwnd, TimerId, TimerIntervalMs, IntPtr.Zero);

        Log.Info("Agent running.");

        while (Native.GetMessage(out var msg, IntPtr.Zero, 0, 0) > 0)
        {
            Native.TranslateMessage(ref msg);
            Native.DispatchMessage(ref msg);
        }

        Log.Info("Message loop exited.");
        return 0;
    }

    private bool CreateHostWindow()
    {
        _wndProc = StaticWndProc;
        var instance = Native.GetModuleHandle(null);

        var cls = new Native.WNDCLASSEX
        {
            cbSize = (uint)Marshal.SizeOf<Native.WNDCLASSEX>(),
            lpfnWndProc = Marshal.GetFunctionPointerForDelegate(_wndProc),
            hInstance = instance,
            lpszClassName = Marshal.StringToHGlobalUni(WindowClass),
        };

        if (Native.RegisterClassEx(ref cls) == 0)
        {
            int err = Marshal.GetLastWin32Error();
            // 1410 == ERROR_CLASS_ALREADY_EXISTS, harmless on a re-entry.
            if (err != 1410)
            {
                Log.Error($"RegisterClassEx failed with error {err}.");
                return false;
            }
        }

        _hwnd = Native.CreateWindowEx(
            (uint)Native.WS_EX_TOOLWINDOW, WindowClass, "Multi-Deck", 0,
            0, 0, 0, 0, IntPtr.Zero, IntPtr.Zero, instance, IntPtr.Zero);

        if (_hwnd == IntPtr.Zero)
        {
            Log.Error($"CreateWindowEx failed with error {Marshal.GetLastWin32Error()}.");
            return false;
        }
        return true;
    }

    /// <summary>
    /// Puts the multi-monitor taskbar setting back in line with the config when
    /// something else has changed it — typically after an --uninstall or a
    /// Windows settings reset.
    ///
    /// Explorer is deliberately NOT restarted here: doing that on every logon
    /// would be far more disruptive than the setting arriving one sign-in late.
    /// </summary>
    private void ReconcileTaskbarSetting()
    {
        if (!_engine.Config.Taskbar.HideOnSecondaryDisplays) return;
        if (!TaskbarController.IsShownOnSecondary()) return;   // already applied

        TaskbarController.Hide(_engine.State);
        _engine.SaveState();
        Log.Info("Taskbar setting re-applied from config; it takes effect at the next sign-in "
               + "(or use the setup wizard to restart Explorer now).");
    }

    private void RegisterPanicHotkey()
    {
        if (!TryParseHotkey(_engine.Config.PanicHotkey, out uint mods, out uint vk))
        {
            Log.Warn($"Unparsable panic hotkey '{_engine.Config.PanicHotkey}'; no emergency stop bound.");
            return;
        }
        _hotkeyRegistered = Native.RegisterHotKey(_hwnd, PanicHotkeyId, mods | Native.MOD_NOREPEAT, vk);
        if (_hotkeyRegistered) Log.Info($"Panic hotkey bound to {_engine.Config.PanicHotkey}.");
        else Log.Warn($"Could not bind {_engine.Config.PanicHotkey}; it is probably taken by another application.");
    }

    private static bool TryParseHotkey(string spec, out uint mods, out uint vk)
    {
        mods = 0; vk = 0;
        if (string.IsNullOrWhiteSpace(spec)) return false;
        foreach (var token in spec.Split('+', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
        {
            switch (token.ToLowerInvariant())
            {
                case "ctrl" or "control": mods |= Native.MOD_CONTROL; break;
                case "alt": mods |= Native.MOD_ALT; break;
                case "shift": mods |= Native.MOD_SHIFT; break;
                case "win": mods |= Native.MOD_WIN; break;
                default:
                    var t = token.ToLowerInvariant();
                    if (t.Length == 1 && t[0] >= 'a' && t[0] <= 'z') vk = (uint)(0x41 + (t[0] - 'a'));
                    else if (t.Length == 1 && t[0] >= '0' && t[0] <= '9') vk = (uint)(0x30 + (t[0] - '0'));
                    else return false;
                    break;
            }
        }
        return vk != 0 && mods != 0;
    }

    // ------------------------------------------------------------- messages

    private static IntPtr StaticWndProc(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
    {
        var self = _instance;
        if (self is null) return Native.DefWindowProc(hwnd, msg, wParam, lParam);
        try { return self.WndProc(hwnd, msg, wParam, lParam); }
        catch (Exception ex)
        {
            Log.Error($"WndProc failed on message 0x{msg:X}.", ex);
            return Native.DefWindowProc(hwnd, msg, wParam, lParam);
        }
    }

    private IntPtr WndProc(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
    {
        if (msg == _taskbarCreatedMessage && _taskbarCreatedMessage != 0)
        {
            Log.Info("Explorer restarted; re-adding the tray icon.");
            _tray?.Readd(Tooltip());
            ScheduleRefresh(2.0);
            return IntPtr.Zero;
        }

        switch (msg)
        {
            case Native.WM_TIMER:
                OnTimer();
                return IntPtr.Zero;

            case Native.WM_DISPLAYCHANGE:
                Log.Info("WM_DISPLAYCHANGE received.");
                ScheduleRefresh(1.2);
                return IntPtr.Zero;

            case Native.WM_DEVICECHANGE:
                ScheduleRefresh(2.0);
                return IntPtr.Zero;

            case Native.WM_SETTINGCHANGE:
                ScheduleRefresh(1.0);
                return IntPtr.Zero;

            case Native.WM_POWERBROADCAST:
                int reason = wParam.ToInt32();
                if (reason is Native.PBT_APMRESUMEAUTOMATIC or Native.PBT_APMRESUMESUSPEND)
                {
                    Log.Info("Resumed from sleep; rebuilding the display map.");
                    ScheduleRefresh(3.0);
                }
                return new IntPtr(1);

            case Native.WM_WTSSESSION_CHANGE:
                int what = wParam.ToInt32();
                if (what is Native.WTS_SESSION_UNLOCK or Native.WTS_SESSION_LOGON)
                {
                    Log.Info("Session unlocked; rebuilding the display map.");
                    ScheduleRefresh(1.5);
                }
                return IntPtr.Zero;

            case Native.WM_HOTKEY:
                if (wParam.ToInt32() == PanicHotkeyId) TogglePanic();
                return IntPtr.Zero;

            case TrayIcon.CallbackMessage:
                uint mouse = (uint)(lParam.ToInt64() & 0xFFFF);
                if (mouse is Native.WM_RBUTTONUP or Native.WM_LBUTTONUP) OnTrayMenu();
                return IntPtr.Zero;

            case Native.WM_CLOSE:
            case Native.WM_DESTROY:
                Native.PostQuitMessage(0);
                return IntPtr.Zero;
        }

        return Native.DefWindowProc(hwnd, msg, wParam, lParam);
    }

    private void ScheduleRefresh(double seconds)
    {
        var due = Stopwatch.GetTimestamp() + (long)(seconds * Stopwatch.Frequency);
        // Always take the later deadline: a burst of hot-plug events should
        // settle completely before we re-read the topology.
        if (due > _refreshDueTicks) _refreshDueTicks = due;
    }

    private void OnTimer()
    {
        if (_refreshDueTicks != 0 && Stopwatch.GetTimestamp() >= _refreshDueTicks)
        {
            _refreshDueTicks = 0;
            _engine.Refresh();
            _scaler.Reset();
            _zoom.Reset();
            _cursor.Reset();
            _tray?.UpdateTooltip(Tooltip());
        }

        if (_configDirty && Stopwatch.GetTimestamp() >= _configReloadDueTicks)
        {
            _configDirty = false;
            if (Stopwatch.GetTimestamp() >= _suppressConfigWatchUntilTicks)
            {
                Log.Info("config.json changed on disk.");
                ReloadConfiguration(notify: false);
            }
        }

        _scaler.Tick();
        _cursor.Tick();
    }

    private void TogglePanic()
    {
        _engine.Active = !_engine.Active;
        if (!_engine.Active)
        {
            _cursor.RestoreSystemCursors();
            _tray?.Notify(Strings.PanicTitle, Strings.PanicBody, warning: true);
            Log.Warn("Emergency stop: all corrections disabled.");
        }
        else
        {
            _tray?.Notify(Strings.ResumedTitle, "", warning: false);
            Log.Info("Corrections re-enabled.");
        }
        _tray?.UpdateTooltip(Tooltip());
    }

    private void OnTrayMenu()
    {
        if (_tray is null) return;
        var cfg = _engine.Config;

        switch (_tray.ShowMenu(_engine))
        {
            case TrayCommand.ToggleEnabled:
                TogglePanic();
                break;

            case TrayCommand.ToggleWindowScaling:
                cfg.WindowScaling.Enabled = !cfg.WindowScaling.Enabled;
                SaveConfigWithoutSelfTrigger();
                break;

            case TrayCommand.ToggleDragPreview:
                cfg.WindowScaling.ShowDragPreview = !cfg.WindowScaling.ShowDragPreview;
                SaveConfigWithoutSelfTrigger();
                break;

            case TrayCommand.ToggleZoom:
                cfg.Zoom.Enabled = !cfg.Zoom.Enabled;
                SaveConfigWithoutSelfTrigger();
                break;

            case TrayCommand.ToggleCursor:
                cfg.Cursor.Enabled = !cfg.Cursor.Enabled;
                if (!cfg.Cursor.Enabled) _cursor.RestoreSystemCursors();
                _cursor.Reset();
                SaveConfigWithoutSelfTrigger();
                break;

            case TrayCommand.ToggleAutostart:
                if (Autostart.IsEnabled()) Autostart.Disable(); else Autostart.Enable();
                break;

            case TrayCommand.RunSetup:
                _cursor.RestoreSystemCursors();
                if (Wizard.Run(_engine))
                {
                    _scaler.Reset();
                    _cursor.Reset();
                    RebindHotkey();
                }
                _tray.UpdateTooltip(Tooltip());
                break;

            case TrayCommand.RestoreCursors:
                _cursor.RestoreSystemCursors();
                _cursor.Reset();
                break;

            case TrayCommand.OpenConfigFolder:
                OpenPath(Paths.Root);
                break;

            case TrayCommand.ReloadConfig:
                ReloadConfiguration();
                break;

            case TrayCommand.OpenLog:
                OpenPath(Log.CurrentFile);
                break;

            case TrayCommand.About:
                ShowAbout();
                break;

            case TrayCommand.Exit:
                Log.Info("Exit requested from the tray menu.");
                Native.PostMessage(_hwnd, Native.WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
                break;
        }
    }

    /// <summary>
    /// Watches config.json so hand edits take effect without a restart or a
    /// menu click. The watcher fires on a thread-pool thread, so it only raises
    /// a flag; the reload itself happens on the message-loop thread, where all
    /// the state it touches lives.
    /// </summary>
    private void WatchConfigFile()
    {
        try
        {
            Directory.CreateDirectory(Paths.Root);
            _configWatcher = new FileSystemWatcher(Paths.Root, "config.json")
            {
                NotifyFilter = NotifyFilters.LastWrite | NotifyFilters.Size | NotifyFilters.FileName,
                EnableRaisingEvents = true,
            };
            _configWatcher.Changed += OnConfigFileTouched;
            _configWatcher.Created += OnConfigFileTouched;
            _configWatcher.Renamed += OnConfigFileTouched;
            Log.Info("Watching config.json for changes.");
        }
        catch (Exception ex)
        {
            // Not fatal: the tray menu still offers an explicit reload.
            Log.Error("Could not watch config.json; use the tray menu to reload.", ex);
        }
    }

    private void OnConfigFileTouched(object sender, FileSystemEventArgs e)
    {
        // Editors write a config file in several bursts; settle before reading.
        _configDirty = true;
        _configReloadDueTicks = Stopwatch.GetTimestamp() + (long)(0.7 * Stopwatch.Frequency);
    }

    /// <summary>
    /// Picks up hand edits to config.json without restarting. Cursors are put
    /// back first, because the new configuration may disable them entirely and
    /// we would otherwise leave a substituted set behind.
    /// </summary>
    /// <summary>
    /// Persists the config and stops the file watcher from treating our own
    /// write as a user edit — otherwise every tray toggle would bounce back
    /// through a reload and a notification.
    /// </summary>
    private void SaveConfigWithoutSelfTrigger()
    {
        _engine.SaveConfig();
        _configDirty = false;
        _suppressConfigWatchUntilTicks = Stopwatch.GetTimestamp() + (long)(1.5 * Stopwatch.Frequency);
    }

    private void ReloadConfiguration(bool notify = true)
    {
        _cursor.RestoreSystemCursors();

        var fresh = ConfigStore.LoadConfig();
        Strings.Init(fresh.Language);
        Log.Level = Enum.TryParse<LogLevel>(fresh.LogLevel, ignoreCase: true, out var level) ? level : LogLevel.Info;

        _engine.ReplaceConfig(fresh);
        _scaler.Reset();
        _zoom.Reset();
        _cursor.Reset();
        RebindHotkey();

        Log.Info("Configuration reloaded from disk.");
        if (notify) _tray?.Notify(Strings.ReloadedTitle, Paths.ConfigFile);
        _tray?.UpdateTooltip(Tooltip());
    }

    private void RebindHotkey()
    {
        if (_hotkeyRegistered)
        {
            Native.UnregisterHotKey(_hwnd, PanicHotkeyId);
            _hotkeyRegistered = false;
        }
        RegisterPanicHotkey();
    }

    private static void OpenPath(string path)
    {
        try
        {
            if (path.Length == 0) return;
            Process.Start(new ProcessStartInfo(path) { UseShellExecute = true });
        }
        catch (Exception ex)
        {
            Log.Error($"Could not open '{path}'.", ex);
        }
    }

    private void ShowAbout()
    {
        var sb = new StringBuilder();
        sb.AppendLine($"Multi-Deck 1.0.0 — {(_engine.Active ? "active" : "paused")}");
        sb.AppendLine();
        foreach (var m in _engine.Monitors)
        {
            var role = ReferenceEquals(m, _engine.Reference) ? "reference" : $"x{_engine.RelativeScale(m):F3}";
            sb.AppendLine($"• {m.Describe()}  [{role}]");
        }
        sb.AppendLine();
        sb.AppendLine($"Window scaling : {_engine.Config.WindowScaling.Enabled}");
        sb.AppendLine($"Auto-zoom      : {_engine.Config.Zoom.Enabled}");
        sb.AppendLine($"Cursor         : {_engine.Config.Cursor.Enabled}");
        sb.AppendLine($"Autostart      : {Autostart.IsEnabled()}");
        sb.AppendLine($"Panic hotkey   : {_engine.Config.PanicHotkey}{(_hotkeyRegistered ? "" : "  (NOT BOUND)")}");
        sb.AppendLine();
        sb.AppendLine(Paths.Root);

        Dialogs.Show(Strings.AppName, Strings.MenuAbout, sb.ToString().TrimEnd(),
            commonButtons: Native.TDCBF_OK_BUTTON);
    }

    private string Tooltip()
    {
        var head = _engine.Active && _engine.Config.Enabled ? Strings.TooltipActive : Strings.TooltipPaused;
        var reference = _engine.Reference;
        if (reference is null) return head;
        return $"{head}\n{reference.FriendlyName} — {_engine.Monitors.Count} display(s)";
    }

    public void Dispose()
    {
        if (_configWatcher is not null)
        {
            _configWatcher.EnableRaisingEvents = false;
            _configWatcher.Dispose();
            _configWatcher = null;
        }

        if (_hotkeyRegistered) Native.UnregisterHotKey(_hwnd, PanicHotkeyId);
        if (_hwnd != IntPtr.Zero)
        {
            Native.KillTimer(_hwnd, TimerId);
            Native.WTSUnRegisterSessionNotification(_hwnd);
        }

        _scaler.Transitioned -= _zoom.OnTransition;
        _scaler.Dispose();
        _cursor.Dispose();          // restores system cursors
        _tray?.Dispose();

        if (_hwnd != IntPtr.Zero) { Native.DestroyWindow(_hwnd); _hwnd = IntPtr.Zero; }
        _instance = null;
        Log.Info("Agent stopped, system state restored.");
    }
}
