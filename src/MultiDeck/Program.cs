using System.Text;

namespace MultiDeck;

internal static class Program
{
    private const string MutexName = @"Local\MultiDeck.Singleton.v1";
    private const string HostWindowClass = "MultiDeckHostWindow";

    private static int Main(string[] args)
    {
        var config = ConfigStore.LoadConfig();
        var state = ConfigStore.LoadState();

        Log.Init(Paths.LogDirectory, config.LogRetentionDays);
        Log.Level = Enum.TryParse<LogLevel>(config.LogLevel, ignoreCase: true, out var level) ? level : LogLevel.Info;
        Strings.Init(config.Language);

        // The agent holds system-wide cursor state. Any exit path, however
        // abnormal, must put it back.
        AppDomain.CurrentDomain.UnhandledException += (_, e) =>
        {
            Log.Error("Unhandled exception; restoring system state.", e.ExceptionObject as Exception ?? new Exception("unknown"));
            EmergencyRestore();
        };
        AppDomain.CurrentDomain.ProcessExit += (_, _) => EmergencyRestore();

        var command = args.FirstOrDefault(a => a.StartsWith("--", StringComparison.Ordinal))?.ToLowerInvariant();

        try
        {
            return command switch
            {
                "--help" or "--?" => Print(Strings.CliUsage),
                "--status" => Print(BuildStatus(config, state)),
                "--install" => CmdInstall(),
                "--uninstall" => CmdUninstall(state, args.Contains("--purge")),
                "--restore" => CmdRestore(state),
                "--diagnose" => CmdDiagnose(config, state),
                "--setup" => CmdSetup(config, state),
                null => CmdRun(config, state),
                _ => Print(Strings.CliUsage),
            };
        }
        catch (Exception ex)
        {
            Log.Error($"Command '{command ?? "run"}' failed.", ex);
            EmergencyRestore();
            return 1;
        }
    }

    // ------------------------------------------------------------- commands

    private static int CmdRun(AppConfig config, AppState state)
    {
        using var mutex = new Mutex(initiallyOwned: true, MutexName, out bool isFirst);
        if (!isFirst)
        {
            Log.Info("Another instance is already running; exiting.");
            return 0;
        }

        var engine = new Engine(config, state);

        if (!state.SetupCompleted)
        {
            Log.Info("No completed setup found; starting the wizard.");
            if (!Wizard.Run(engine))
            {
                Dialogs.Show(Strings.AppName, Strings.AppName, Strings.SetupCancelled,
                    commonButtons: Native.TDCBF_OK_BUTTON);
                return 0;
            }
        }

        using var host = new AppHost(engine);
        return host.Run();
    }

    private static int CmdSetup(AppConfig config, AppState state)
    {
        // Hand the request to the running instance so there is never a second
        // agent fighting over cursor state.
        var running = Native.FindWindow(HostWindowClass, null);
        if (running != IntPtr.Zero)
        {
            return Print(Strings.IsFrench
                ? "Multi-Deck est déjà lancé. Utilise « Relancer la configuration… » dans le menu de la zone de notification."
                : "Multi-Deck is already running. Use \"Run setup again…\" from the notification-area menu.");
        }

        using var mutex = new Mutex(initiallyOwned: true, MutexName, out bool isFirst);
        if (!isFirst) return 0;

        var engine = new Engine(config, state);
        if (!Wizard.Run(engine)) return 0;

        using var host = new AppHost(engine);
        return host.Run();
    }

    private static int CmdInstall()
    {
        bool ok = Autostart.Enable();
        if (!ok) return Print("Autostart could not be enabled; see the log.");

        // Report what actually got registered, not what we hoped for: Deploy()
        // falls back to the current location when the copy cannot be made.
        var registered = Autostart.RegisteredCommand() ?? "(none — check the log)";
        bool deployed = registered.Contains(Autostart.InstalledPath, StringComparison.OrdinalIgnoreCase);

        var sb = new StringBuilder();
        sb.AppendLine($"Autostart : {registered}");
        sb.AppendLine("            registered for the current user (HKCU, no elevation)");
        sb.AppendLine();
        sb.AppendLine(deployed
            ? "The agent runs from its own copy under LocalAppData, so this build\ndirectory can be moved or deleted without breaking startup."
            : "WARNING: the agent could not be copied to LocalAppData, so autostart\npoints at the current location. Moving or deleting it will break startup.\nSee the log for the reason.");
        return Print(sb.ToString());
    }

    private static int CmdUninstall(AppState state, bool purge)
    {
        var report = new StringBuilder();

        StopRunningInstance(report);

        report.AppendLine(Autostart.Disable() ? "Autostart removed." : "Autostart could not be removed.");

        if (state.TaskbarBackupCaptured)
        {
            if (TaskbarController.Restore(state))
            {
                report.AppendLine("Taskbar setting restored.");
                TaskbarController.RestartExplorer();
                report.AppendLine("Explorer restarted.");
            }
        }
        else
        {
            report.AppendLine("No taskbar change to undo.");
        }

        EmergencyRestore();
        report.AppendLine("System cursors restored.");

        if (purge)
        {
            try
            {
                if (Directory.Exists(Paths.Root)) Directory.Delete(Paths.Root, recursive: true);
                report.AppendLine($"Removed {Paths.Root}");
            }
            catch (Exception ex)
            {
                // Expected when uninstalling from the installed copy: a running
                // executable cannot delete itself.
                report.AppendLine($"Could not fully remove {Paths.Root}: {ex.Message}");
                report.AppendLine("Delete that folder manually once this process has exited.");
            }
        }
        else
        {
            report.AppendLine($"Configuration, logs and the installed copy kept in {Paths.Root}");
            report.AppendLine("Run with --uninstall --purge to remove them too.");
        }

        report.AppendLine();
        report.AppendLine("Multi-Deck has undone every change it made. You can delete the executable.");
        return Print(report.ToString());
    }

    private static int CmdRestore(AppState state)
    {
        var report = new StringBuilder();
        EmergencyRestore();
        report.AppendLine("System cursors restored.");

        if (state.TaskbarBackupCaptured && TaskbarController.Restore(state))
        {
            TaskbarController.RestartExplorer();
            report.AppendLine("Taskbar setting restored, Explorer restarted.");
        }
        return Print(report.ToString());
    }

    /// <summary>
    /// Writes one self-contained file describing the machine, the displays and
    /// the current settings. Meant to be attachable to a bug report without the
    /// reporter having to gather anything by hand.
    /// </summary>
    private static int CmdDiagnose(AppConfig config, AppState state)
    {
        var engine = new Engine(config, state);
        var sb = new StringBuilder();

        sb.AppendLine("# Multi-Deck diagnostics");
        sb.AppendLine();
        sb.AppendLine($"- Generated : {DateTime.Now:yyyy-MM-dd HH:mm:ss}");
        sb.AppendLine($"- Version   : 1.0.0");
        sb.AppendLine($"- OS        : {Environment.OSVersion.VersionString}");
        sb.AppendLine($"- 64-bit OS : {Environment.Is64BitOperatingSystem}");
        sb.AppendLine($"- Executable: {Autostart.ExecutablePath}");
        sb.AppendLine($"- Installed : {Autostart.IsRunningFromInstalledLocation}");
        sb.AppendLine($"- Autostart : {Autostart.RegisteredCommand() ?? "(not registered)"}");
        sb.AppendLine($"- Agent live: {Native.FindWindow(HostWindowClass, null) != IntPtr.Zero}");
        sb.AppendLine();

        sb.AppendLine("## Displays");
        sb.AppendLine();
        sb.AppendLine("Serial numbers below identify your hardware; strip them if you would");
        sb.AppendLine("rather not publish them.");
        sb.AppendLine();
        foreach (var m in engine.Monitors)
        {
            sb.AppendLine($"### {m.FriendlyName} ({m.HardwareId})"
                        + (ReferenceEquals(m, engine.Reference) ? "  — REFERENCE" : ""));
            sb.AppendLine("```");
            sb.AppendLine($"key         {m.StableKey}");
            sb.AppendLine($"device path {m.DevicePath}");
            sb.AppendLine($"gdi name    {m.GdiName}");
            sb.AppendLine($"bounds      {m.Bounds}");
            sb.AppendLine($"work area   {m.Work}");
            sb.AppendLine($"primary     {m.IsPrimary}");
            sb.AppendLine($"pixels      {m.PixelWidth} x {m.PixelHeight}");
            sb.AppendLine($"physical    {m.WidthMm:F1} x {m.HeightMm:F1} mm  ({m.DiagonalInches:F2} in)");
            sb.AppendLine($"density     {m.Ppi:F3} PPI");
            sb.AppendLine($"windows dpi {m.EffectiveDpi} ({m.ScaleFactor * 100:F0}%)");
            sb.AppendLine($"ratio       x{engine.RelativeScale(m):F4}");
            sb.AppendLine($"managed     {engine.IsManaged(m)}");
            sb.AppendLine("```");
            sb.AppendLine();
        }

        sb.AppendLine("## config.json");
        sb.AppendLine();
        sb.AppendLine("```json");
        sb.AppendLine(SafeRead(Paths.ConfigFile));
        sb.AppendLine("```");
        sb.AppendLine();

        sb.AppendLine("## state.json");
        sb.AppendLine();
        sb.AppendLine("```json");
        sb.AppendLine(SafeRead(Paths.StateFile));
        sb.AppendLine("```");
        sb.AppendLine();

        sb.AppendLine("## Recent log");
        sb.AppendLine();
        sb.AppendLine("```");
        sb.AppendLine(TailLog(200));
        sb.AppendLine("```");

        var path = Path.Combine(Paths.Root, $"diagnostics-{DateTime.Now:yyyyMMdd-HHmmss}.md");
        try
        {
            Directory.CreateDirectory(Paths.Root);
            File.WriteAllText(path, sb.ToString());
            return Print($"Diagnostics written to:\n  {path}");
        }
        catch (Exception ex)
        {
            Log.Error("Could not write the diagnostics file.", ex);
            return Print($"Could not write diagnostics: {ex.Message}");
        }
    }

    private static string SafeRead(string path)
    {
        try { return File.Exists(path) ? File.ReadAllText(path).TrimEnd() : "(absent)"; }
        catch (Exception ex) { return $"(unreadable: {ex.Message})"; }
    }

    private static string TailLog(int lines)
    {
        try
        {
            if (!Directory.Exists(Paths.LogDirectory)) return "(no log directory)";
            var newest = new DirectoryInfo(Paths.LogDirectory)
                .GetFiles("multideck-*.log")
                .OrderByDescending(f => f.LastWriteTimeUtc)
                .FirstOrDefault();
            if (newest is null) return "(no log file)";
            var all = File.ReadAllLines(newest.FullName);
            return string.Join(Environment.NewLine, all.Skip(Math.Max(0, all.Length - lines)));
        }
        catch (Exception ex) { return $"(unreadable: {ex.Message})"; }
    }

    private static void StopRunningInstance(StringBuilder report)
    {
        var running = Native.FindWindow(HostWindowClass, null);
        if (running == IntPtr.Zero) return;

        Native.PostMessage(running, Native.WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
        report.AppendLine("Running instance asked to exit.");

        for (int i = 0; i < 30 && Native.FindWindow(HostWindowClass, null) != IntPtr.Zero; i++)
            Thread.Sleep(100);
    }

    // ------------------------------------------------------------- reporting

    private static string BuildStatus(AppConfig config, AppState state)
    {
        var engine = new Engine(config, state);
        var sb = new StringBuilder();

        sb.AppendLine("Multi-Deck 1.0.0");
        sb.AppendLine($"Setup completed : {state.SetupCompleted}{(state.SetupDate.Length > 0 ? $" ({state.SetupDate})" : "")}");
        sb.AppendLine($"Autostart       : {Autostart.IsEnabled()}");
        sb.AppendLine($"Config          : {Paths.ConfigFile}");
        sb.AppendLine($"Logs            : {Paths.LogDirectory}");
        sb.AppendLine();
        sb.AppendLine("Displays:");

        foreach (var m in engine.Monitors)
        {
            bool isRef = ReferenceEquals(m, engine.Reference);
            sb.AppendLine($"  {(isRef ? "*" : " ")} {m.Describe()}");
            sb.AppendLine($"      key      {m.StableKey}");
            sb.AppendLine($"      physical {m.WidthMm:F0} x {m.HeightMm:F0} mm  ->  {m.Ppi:F2} PPI");
            sb.AppendLine($"      ratio    x{engine.RelativeScale(m):F4}  managed={engine.IsManaged(m)}");
        }

        sb.AppendLine();
        sb.AppendLine($"Window scaling : {config.WindowScaling.Enabled}");
        sb.AppendLine($"Auto-zoom      : {config.Zoom.Enabled} ({config.Zoom.Profiles.Count} profiles)");
        sb.AppendLine($"Cursor         : {config.Cursor.Enabled}");
        sb.AppendLine($"Hide taskbar   : {config.Taskbar.HideOnSecondaryDisplays}");
        sb.AppendLine($"Panic hotkey   : {config.PanicHotkey}");
        sb.AppendLine();
        sb.AppendLine(engine.HasWorkToDo()
            ? "This machine has displays of differing density: Multi-Deck has work to do."
            : "All managed displays have the same density: Multi-Deck would do nothing here.");

        return sb.ToString();
    }

    /// <summary>
    /// Reloads the user's real cursor set. Safe to call any number of times and
    /// from any exit path, including an unhandled exception.
    /// </summary>
    private static void EmergencyRestore()
    {
        try { Native.SystemParametersInfo(Native.SPI_SETCURSORS, 0, IntPtr.Zero, Native.SPIF_SENDCHANGE); }
        catch { /* nothing useful left to do */ }
    }

    /// <summary>
    /// Writes to the parent console when launched from a terminal, and falls
    /// back to a dialog when launched from Explorer, since this is a WinExe and
    /// has no console of its own.
    /// </summary>
    private static int Print(string text)
    {
        if (Native.AttachConsole(Native.ATTACH_PARENT_PROCESS))
        {
            try
            {
                Console.Out.WriteLine();
                Console.Out.WriteLine(text);
                Console.Out.Flush();
            }
            finally { Native.FreeConsole(); }
        }
        else
        {
            Dialogs.Show(Strings.AppName, Strings.AppName, text,
                commonButtons: Native.TDCBF_OK_BUTTON);
        }
        return 0;
    }
}
