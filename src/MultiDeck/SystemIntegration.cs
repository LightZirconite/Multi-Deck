using System.Diagnostics;
using Microsoft.Win32;

namespace MultiDeck;

/// <summary>
/// Registers Multi-Deck to start with the user's session.
/// A per-user Run entry only: no service, no scheduled task, no elevation, and
/// removing it is a single registry delete.
/// </summary>
internal static class Autostart
{
    private const string RunKey = @"Software\Microsoft\Windows\CurrentVersion\Run";
    private const string ValueName = "Multi-Deck";

    public static string ExecutablePath =>
        Environment.ProcessPath ?? Path.Combine(AppContext.BaseDirectory, "MultiDeck.exe");

    /// <summary>
    /// Where the agent lives once installed. Autostart must never point into a
    /// build output or a downloads folder: moving or deleting that directory
    /// would silently break startup with no diagnostic.
    /// </summary>
    public static string InstalledPath => Path.Combine(Paths.Root, "bin", "MultiDeck.exe");

    public static bool IsRunningFromInstalledLocation =>
        string.Equals(ExecutablePath, InstalledPath, StringComparison.OrdinalIgnoreCase);

    /// <summary>
    /// Copies the running executable to its permanent home and returns the path
    /// that should be registered. Falls back to the current path if the copy
    /// cannot be made, so autostart is still registered rather than silently
    /// skipped.
    /// </summary>
    public static string Deploy()
    {
        if (IsRunningFromInstalledLocation) return InstalledPath;

        try
        {
            var dir = Path.GetDirectoryName(InstalledPath)!;
            Directory.CreateDirectory(dir);
            File.Copy(ExecutablePath, InstalledPath, overwrite: true);
            Log.Info($"Deployed to {InstalledPath}");
            return InstalledPath;
        }
        catch (IOException ex)
        {
            // Almost always "the file is in use": an already-installed instance
            // is running. That copy is the same application, so registering it
            // is correct.
            if (File.Exists(InstalledPath))
            {
                Log.Info($"{InstalledPath} is in use; keeping the existing deployment. ({ex.Message})");
                return InstalledPath;
            }
            Log.Error("Deployment failed; autostart will point at the current location.", ex);
            return ExecutablePath;
        }
        catch (Exception ex)
        {
            Log.Error("Deployment failed; autostart will point at the current location.", ex);
            return ExecutablePath;
        }
    }

    /// <summary>The command line currently registered for startup, or null.</summary>
    public static string? RegisteredCommand()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKey);
            return key?.GetValue(ValueName) as string;
        }
        catch (Exception ex)
        {
            Log.Error("Could not read the autostart entry.", ex);
            return null;
        }
    }

    public static bool IsEnabled()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKey);
            return key?.GetValue(ValueName) is string s && s.Length > 0;
        }
        catch (Exception ex)
        {
            Log.Error("Could not read the autostart entry.", ex);
            return false;
        }
    }

    public static bool Enable()
    {
        try
        {
            var target = Deploy();
            using var key = Registry.CurrentUser.CreateSubKey(RunKey, writable: true);
            key?.SetValue(ValueName, $"\"{target}\"", RegistryValueKind.String);
            Log.Info($"Autostart enabled: {target}");
            return true;
        }
        catch (Exception ex)
        {
            Log.Error("Could not write the autostart entry.", ex);
            return false;
        }
    }

    public static bool Disable()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunKey, writable: true);
            if (key?.GetValue(ValueName) is not null) key.DeleteValue(ValueName, throwOnMissingValue: false);
            Log.Info("Autostart disabled.");
            return true;
        }
        catch (Exception ex)
        {
            Log.Error("Could not remove the autostart entry.", ex);
            return false;
        }
    }
}

/// <summary>
/// Shows or hides the taskbar on secondary displays.
///
/// The taskbar is rendered by Explorer at the display's own scale factor, and
/// Windows has no scale below 100%. Nothing in user space can shrink it, so
/// hiding it is the only available relief. The pre-existing setting is recorded
/// in state.json before the first change and restored on uninstall.
/// </summary>
internal static class TaskbarController
{
    private const string AdvancedKey = @"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
    private const string ValueName = "MMTaskbarEnabled";

    /// <summary>True when the taskbar is currently shown on secondary displays (the Windows default).</summary>
    public static bool IsShownOnSecondary()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(AdvancedKey);
            var value = key?.GetValue(ValueName);
            return value is not int i || i != 0;   // absent or non-zero == shown
        }
        catch (Exception ex)
        {
            Log.Error("Could not read the taskbar setting.", ex);
            return true;
        }
    }

    public static void CaptureBackup(AppState state)
    {
        if (state.TaskbarBackupCaptured) return;
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(AdvancedKey);
            var value = key?.GetValue(ValueName);
            state.TaskbarBackupHadValue = value is int;
            state.TaskbarBackupValue = value is int i ? i : 0;
            state.TaskbarBackupCaptured = true;
            Log.Info($"Taskbar setting backed up (present={state.TaskbarBackupHadValue}, value={state.TaskbarBackupValue}).");
        }
        catch (Exception ex)
        {
            Log.Error("Could not back up the taskbar setting.", ex);
        }
    }

    /// <summary>
    /// Seeds the backup with a known-good value. Used when the original state
    /// was observed before Multi-Deck existed on this machine.
    /// </summary>
    public static void SeedBackup(AppState state, bool hadValue, int value)
    {
        state.TaskbarBackupCaptured = true;
        state.TaskbarBackupHadValue = hadValue;
        state.TaskbarBackupValue = value;
    }

    public static bool Hide(AppState state)
    {
        CaptureBackup(state);
        return Write(0);
    }

    public static bool Restore(AppState state)
    {
        if (!state.TaskbarBackupCaptured)
        {
            Log.Warn("No taskbar backup recorded; leaving the current setting alone.");
            return false;
        }

        try
        {
            using var key = Registry.CurrentUser.CreateSubKey(AdvancedKey, writable: true);
            if (key is null) return false;

            if (state.TaskbarBackupHadValue)
            {
                key.SetValue(ValueName, state.TaskbarBackupValue, RegistryValueKind.DWord);
                Log.Info($"Taskbar setting restored to {state.TaskbarBackupValue}.");
            }
            else
            {
                key.DeleteValue(ValueName, throwOnMissingValue: false);
                Log.Info("Taskbar setting restored (value removed, back to the Windows default).");
            }
            return true;
        }
        catch (Exception ex)
        {
            Log.Error("Could not restore the taskbar setting.", ex);
            return false;
        }
    }

    private static bool Write(int value)
    {
        try
        {
            using var key = Registry.CurrentUser.CreateSubKey(AdvancedKey, writable: true);
            key?.SetValue(ValueName, value, RegistryValueKind.DWord);
            Log.Info($"Taskbar setting written: {ValueName}={value}.");
            return true;
        }
        catch (Exception ex)
        {
            Log.Error("Could not write the taskbar setting.", ex);
            return false;
        }
    }

    /// <summary>
    /// Explorer only re-reads this setting when it starts. Restarting it is the
    /// documented way to apply the change; it takes a couple of seconds and does
    /// not affect any other running application.
    /// </summary>
    public static void RestartExplorer()
    {
        try
        {
            foreach (var p in Process.GetProcessesByName("explorer"))
            {
                try { p.Kill(); } catch { /* another session, or already gone */ }
            }
            Log.Info("Explorer restarted to apply the taskbar change.");
        }
        catch (Exception ex)
        {
            Log.Error("Could not restart Explorer.", ex);
        }
    }
}
