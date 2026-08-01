using System.Text.Json;
using System.Text.Json.Serialization;

namespace MultiDeck;

// ---------------------------------------------------------------- model

internal sealed class MonitorRule
{
    /// <summary>Human-readable label. Purely cosmetic, keeps the file legible.</summary>
    public string Name { get; set; } = "";

    /// <summary>When false, Multi-Deck never touches windows on this display.</summary>
    public bool Manage { get; set; } = true;

    /// <summary>
    /// Forces a correction ratio relative to the reference display.
    /// Null means "derive it from the EDID pixel densities", which is what you
    /// want in almost every case.
    /// </summary>
    public double? ScaleOverride { get; set; }
}

internal sealed class WindowScalingOptions
{
    public bool Enabled { get; set; } = true;

    /// <summary>Executable base names (no path, no extension), case-insensitive.</summary>
    public List<string> ExcludedProcesses { get; set; } = new()
    {
        "steam", "steamwebhelper", "gameoverlayui",
        "cs2", "hl2", "gmod",
        "explorer",
    };

    public bool SkipMaximized { get; set; } = true;
    public bool SkipFullscreen { get; set; } = true;

    /// <summary>Delay before acting on a programmatic move, letting animations settle.</summary>
    public int SettleDelayMs { get; set; } = 150;

    /// <summary>Windows smaller than this (either axis, in pixels) are left alone.</summary>
    public int MinWindowSize { get; set; } = 120;
}

internal sealed class ZoomProfile
{
    public List<string> Processes { get; set; } = new();

    public string ResetKey { get; set; } = "ctrl+0";
    public string StepDownKey { get; set; } = "ctrl+minus";

    /// <summary>
    /// Zoom factors reachable by pressing StepDownKey n times after ResetKey.
    /// Index 0 must be 1.0 (the reset state). Multi-Deck picks the entry closest
    /// to the display's correction ratio, so the same profile works on any
    /// hardware combination.
    /// </summary>
    public List<double> Ladder { get; set; } = new() { 1.0 };
}

internal sealed class ZoomOptions
{
    public bool Enabled { get; set; } = true;

    /// <summary>Minimum interval between two zoom sequences for the same window.</summary>
    public int CooldownMs { get; set; } = 1500;

    /// <summary>Delay between synthesized keystrokes.</summary>
    public int KeyDelayMs { get; set; } = 35;

    public List<ZoomProfile> Profiles { get; set; } = DefaultProfiles();

    public static List<ZoomProfile> DefaultProfiles() => new()
    {
        new ZoomProfile
        {
            // Chromium and Electron share one zoom ladder. 75% is a native stop,
            // so on a 1440p/1080p pair the match is exact.
            Processes = new List<string>
            {
                "chrome", "msedge", "brave", "vivaldi", "opera", "thorium",
                "spotify", "vesktop", "discord", "chatgpt", "claude", "stremio",
                "slack", "notion", "obsidian", "whatsapp", "signal", "postman",
                "figma", "teams", "code - insiders",
            },
            ResetKey = "ctrl+0",
            StepDownKey = "ctrl+minus",
            Ladder = new List<double> { 1.0, 0.90, 0.80, 0.75, 0.67, 0.50, 0.33, 0.25 },
        },
        new ZoomProfile
        {
            // VS Code zooms by powers of 1.2 and resets on Ctrl+NumPad0.
            // window.zoomPerWindow (on by default) keeps this per-window.
            Processes = new List<string> { "code" },
            ResetKey = "ctrl+numpad0",
            StepDownKey = "ctrl+minus",
            Ladder = new List<double> { 1.0, 0.8333, 0.6944, 0.5787, 0.4823 },
        },
        new ZoomProfile
        {
            // Windows Terminal steps the font size by 1pt from a 12pt default.
            Processes = new List<string> { "windowsterminal", "wt" },
            ResetKey = "ctrl+0",
            StepDownKey = "ctrl+minus",
            Ladder = new List<double> { 1.0, 11 / 12.0, 10 / 12.0, 9 / 12.0, 8 / 12.0, 7 / 12.0 },
        },
    };
}

internal sealed class CursorOptions
{
    /// <summary>
    /// Replaces the system cursor set with a scaled-down copy while the pointer
    /// sits on a lower-density display. Uses SetSystemCursor, so no registry
    /// write and no WM_SETTINGCHANGE broadcast on every crossing.
    /// </summary>
    public bool Enabled { get; set; } = true;

    /// <summary>
    /// Kept short on purpose: anything slower and the pointer is visibly the
    /// wrong size for a moment after crossing. SetSystemCursor is cheap — no
    /// registry write, no WM_SETTINGCHANGE broadcast — so a tight loop costs
    /// nothing measurable.
    /// </summary>
    public int PollMs { get; set; } = 50;
    public int DebounceMs { get; set; } = 80;

    /// <summary>Base cursor size in pixels on the reference display.</summary>
    public int BaseSize { get; set; } = 32;
}

internal sealed class TaskbarOptions
{
    /// <summary>
    /// Windows cannot render the taskbar below 100%, so the only relief on a
    /// lower-density secondary display is to not show it there at all.
    /// Applying this restarts Explorer.
    /// </summary>
    public bool HideOnSecondaryDisplays { get; set; }
}

internal sealed class AppConfig
{
    public int Version { get; set; } = 1;

    /// <summary>"auto", "en" or "fr".</summary>
    public string Language { get; set; } = "auto";

    public bool Enabled { get; set; } = true;

    /// <summary>
    /// StableKey of the display whose apparent size is the target. Everything
    /// else is corrected to match it. Empty means "use the primary display".
    /// </summary>
    public string ReferenceMonitor { get; set; } = "";

    /// <summary>Keyed by MonitorInfo.StableKey.</summary>
    public Dictionary<string, MonitorRule> Monitors { get; set; } = new();

    public WindowScalingOptions WindowScaling { get; set; } = new();
    public ZoomOptions Zoom { get; set; } = new();
    public CursorOptions Cursor { get; set; } = new();
    public TaskbarOptions Taskbar { get; set; } = new();

    public string LogLevel { get; set; } = "Info";
    public int LogRetentionDays { get; set; } = 7;

    /// <summary>Emergency stop. Disables every correction and restores cursors.</summary>
    public string PanicHotkey { get; set; } = "ctrl+alt+shift+d";
}

/// <summary>
/// Tool-owned state, kept separate from the user-editable config so that
/// hand-editing config.json can never destroy a restore point.
/// </summary>
internal sealed class AppState
{
    public bool SetupCompleted { get; set; }
    public string SetupVersion { get; set; } = "";
    public string SetupDate { get; set; } = "";

    /// <summary>True once we have recorded the pre-Multi-Deck taskbar setting.</summary>
    public bool TaskbarBackupCaptured { get; set; }

    /// <summary>False means the registry value did not exist before we touched it.</summary>
    public bool TaskbarBackupHadValue { get; set; }

    public int TaskbarBackupValue { get; set; }
}

// ------------------------------------------------------------ serialization

[JsonSerializable(typeof(AppConfig))]
[JsonSerializable(typeof(AppState))]
internal sealed partial class ConfigJsonContext : JsonSerializerContext
{
}

internal static class Paths
{
    public static string Root { get; } = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Multi-Deck");

    public static string ConfigFile => Path.Combine(Root, "config.json");
    public static string StateFile => Path.Combine(Root, "state.json");
    public static string LogDirectory => Path.Combine(Root, "logs");
}

internal static class ConfigStore
{
    private static readonly ConfigJsonContext Context = new(new JsonSerializerOptions
    {
        WriteIndented = true,
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        PropertyNameCaseInsensitive = true,
        AllowTrailingCommas = true,
        ReadCommentHandling = JsonCommentHandling.Skip,
        DefaultIgnoreCondition = JsonIgnoreCondition.Never,
    });

    public static AppConfig LoadConfig()
    {
        try
        {
            if (!File.Exists(Paths.ConfigFile)) return new AppConfig();
            var json = File.ReadAllText(Paths.ConfigFile);
            var cfg = JsonSerializer.Deserialize(json, Context.AppConfig);
            if (cfg is not null) return cfg;
            Log.Warn("config.json deserialized to null; using defaults.");
        }
        catch (Exception ex)
        {
            Log.Error("config.json is unreadable; falling back to defaults.", ex);
            QuarantineInvalid(Paths.ConfigFile);
        }
        return new AppConfig();
    }

    public static void SaveConfig(AppConfig config)
    {
        Directory.CreateDirectory(Paths.Root);
        WriteAtomic(Paths.ConfigFile, JsonSerializer.Serialize(config, Context.AppConfig));
    }

    public static AppState LoadState()
    {
        try
        {
            if (!File.Exists(Paths.StateFile)) return new AppState();
            var json = File.ReadAllText(Paths.StateFile);
            return JsonSerializer.Deserialize(json, Context.AppState) ?? new AppState();
        }
        catch (Exception ex)
        {
            Log.Error("state.json is unreadable; a fresh one will be created.", ex);
            QuarantineInvalid(Paths.StateFile);
            return new AppState();
        }
    }

    public static void SaveState(AppState state)
    {
        Directory.CreateDirectory(Paths.Root);
        WriteAtomic(Paths.StateFile, JsonSerializer.Serialize(state, Context.AppState));
    }

    /// <summary>
    /// Write to a temporary file then replace, so a crash mid-write can never
    /// leave a truncated config behind.
    /// </summary>
    private static void WriteAtomic(string path, string content)
    {
        var tmp = path + ".tmp";
        File.WriteAllText(tmp, content);
        File.Move(tmp, path, overwrite: true);
    }

    private static void QuarantineInvalid(string path)
    {
        try
        {
            if (File.Exists(path))
                File.Move(path, path + ".invalid", overwrite: true);
        }
        catch { /* best effort */ }
    }
}
