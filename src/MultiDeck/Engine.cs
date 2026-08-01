namespace MultiDeck;

/// <summary>
/// Owns the display model: who the reference is, which displays are managed,
/// and by how much each one must be corrected. Everything else asks this.
/// </summary>
internal sealed class Engine
{
    private readonly object _gate = new();
    private List<MonitorInfo> _monitors = new();
    private MonitorInfo? _reference;

    public AppConfig Config { get; private set; }
    public AppState State { get; private set; }

    /// <summary>Master switch, flipped by the tray menu and the panic hotkey.</summary>
    public bool Active { get; set; } = true;

    public event Action? DisplaysChanged;

    public Engine(AppConfig config, AppState state)
    {
        Config = config;
        State = state;
        Refresh();
    }

    public List<MonitorInfo> Monitors { get { lock (_gate) return _monitors; } }
    public MonitorInfo? Reference { get { lock (_gate) return _reference; } }

    public void ReplaceConfig(AppConfig config)
    {
        lock (_gate) Config = config;
        Refresh();
    }

    public void SaveConfig() => ConfigStore.SaveConfig(Config);
    public void SaveState() => ConfigStore.SaveState(State);

    /// <summary>
    /// Re-reads the physical display topology. Safe to call as often as needed;
    /// it is the single recovery path after hot-plug, dock, resume and unlock.
    /// </summary>
    public void Refresh()
    {
        List<MonitorInfo> monitors = Displays.Enumerate();
        MonitorInfo? reference = null;

        if (Config.ReferenceMonitor.Length > 0)
            reference = monitors.FirstOrDefault(m => m.StableKey == Config.ReferenceMonitor);

        // Falling back to the primary keeps the tool working when the configured
        // reference is unplugged, instead of silently doing nothing.
        reference ??= monitors.FirstOrDefault(m => m.IsPrimary) ?? monitors.FirstOrDefault();

        lock (_gate)
        {
            _monitors = monitors;
            _reference = reference;
        }

        Log.Info($"Displays: {monitors.Count} active, reference = {reference?.Describe() ?? "none"}");
        foreach (var m in monitors)
            Log.Debug($"  {m.StableKey,-32} {m.Describe()}  ratio={RelativeScale(m):F4}  managed={IsManaged(m)}");

        DisplaysChanged?.Invoke();
    }

    /// <summary>
    /// Correction factor to apply to a window arriving on <paramref name="monitor"/>
    /// from the reference display, so it keeps the same apparent physical size.
    /// </summary>
    public double RelativeScale(MonitorInfo monitor)
    {
        var reference = Reference;
        if (reference is null || ReferenceEquals(monitor, reference)) return 1.0;

        if (Config.Monitors.TryGetValue(monitor.StableKey, out var rule) && rule.ScaleOverride is { } forced)
            return Clamp(forced);

        if (monitor.Ppi <= 1 || reference.Ppi <= 1)
        {
            // Without EDID dimensions there is no honest ratio to compute.
            // Doing nothing beats guessing and resizing every window wrongly.
            return 1.0;
        }

        return Clamp(monitor.Ppi / reference.Ppi);
    }

    /// <summary>Guards against absurd values from a malformed EDID or a typo in the config.</summary>
    private static double Clamp(double v) => double.IsFinite(v) ? Math.Clamp(v, 0.25, 4.0) : 1.0;

    public bool IsManaged(MonitorInfo monitor)
    {
        if (Config.Monitors.TryGetValue(monitor.StableKey, out var rule) && !rule.Manage) return false;
        return true;
    }

    /// <summary>
    /// True when the pair actually differs enough to be worth acting on.
    /// One percent is well below what the eye resolves and well above float noise.
    /// </summary>
    public bool NeedsCorrection(MonitorInfo from, MonitorInfo to)
    {
        if (ReferenceEquals(from, to)) return false;
        if (!IsManaged(from) || !IsManaged(to)) return false;
        var factor = RelativeScale(to) / RelativeScale(from);
        return Math.Abs(factor - 1.0) > 0.01;
    }

    public double TransitionFactor(MonitorInfo from, MonitorInfo to)
    {
        var f = RelativeScale(to) / RelativeScale(from);
        return double.IsFinite(f) && f > 0 ? f : 1.0;
    }

    /// <summary>
    /// True when at least two managed displays differ in density. Used to decide
    /// whether the tool has any reason to exist on this machine right now.
    /// </summary>
    public bool HasWorkToDo()
    {
        var managed = Monitors.Where(IsManaged).ToList();
        if (managed.Count < 2) return false;
        for (int i = 0; i < managed.Count; i++)
            for (int j = i + 1; j < managed.Count; j++)
                if (NeedsCorrection(managed[i], managed[j])) return true;
        return false;
    }
}
