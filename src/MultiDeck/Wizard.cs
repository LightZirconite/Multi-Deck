using System.Text;

namespace MultiDeck;

/// <summary>
/// First-run setup. Detects the hardware, derives the correction ratios from
/// the panels themselves and asks the few questions that cannot be inferred.
///
/// Nothing about any specific monitor is hard-coded: reinstall Windows, plug in
/// different displays, and running the wizard again is enough.
/// </summary>
internal static class Wizard
{
    private const int RadioBase = 1000;

    public static bool Run(Engine engine)
    {
        engine.Refresh();
        var monitors = engine.Monitors;

        if (monitors.Count == 0)
        {
            Log.Warn("Setup aborted: no display detected.");
            return false;
        }

        // ---------------------------------------------------------- overview

        if (Dialogs.Show(
                Strings.SetupTitle,
                Strings.WelcomeHeading,
                Strings.WelcomeIntro + "\n\n" + DescribeMonitors(monitors),
                commonButtons: Native.TDCBF_OK_BUTTON | Native.TDCBF_CANCEL_BUTTON,
                expandedInfo: Diagnostics(monitors)) != Native.IDOK)
        {
            Log.Info("Setup cancelled at the overview step.");
            return false;
        }

        // -------------------------------------------------- reference choice

        var choices = new List<Dialogs.Choice>();
        for (int i = 0; i < monitors.Count; i++)
            choices.Add(new Dialogs.Choice(RadioBase + i, monitors[i].Describe()));

        int defaultIndex = Math.Max(0, monitors.FindIndex(m => m.IsPrimary));

        if (Dialogs.ShowWithRadio(
                Strings.SetupTitle,
                Strings.ChooseReferenceHeading,
                Strings.ChooseReferenceBody,
                choices,
                out int selectedRadio,
                defaultRadio: RadioBase + defaultIndex) != Native.IDOK)
        {
            Log.Info("Setup cancelled at the reference step.");
            return false;
        }

        int referenceIndex = Math.Clamp(selectedRadio - RadioBase, 0, monitors.Count - 1);
        var reference = monitors[referenceIndex];

        // Commit the reference before computing the plan, so RelativeScale()
        // reports what the user actually chose.
        var config = engine.Config;
        config.ReferenceMonitor = reference.StableKey;
        config.Monitors.Clear();
        foreach (var m in monitors)
        {
            config.Monitors[m.StableKey] = new MonitorRule
            {
                Name = m.FriendlyName.Length > 0 ? m.FriendlyName : m.HardwareId,
                Manage = true,
                ScaleOverride = null,
            };
        }
        engine.ReplaceConfig(config);

        // ------------------------------------------------- per-display opt-in
        // Asked rather than inferred: a display can be physically correct to
        // correct and still be one the user never wants touched.

        foreach (var m in engine.Monitors)
        {
            if (ReferenceEquals(m, engine.Reference)) continue;

            if (m.Ppi <= 1)
            {
                config.Monitors[m.StableKey].Manage = false;
                Log.Info($"'{m.FriendlyName}' has no usable EDID dimensions; excluded from correction.");
                continue;
            }

            double ratio = engine.RelativeScale(m);
            if (Math.Abs(ratio - 1.0) <= 0.01) continue;   // nothing to decide

            bool manage = Dialogs.Ask(
                Strings.SetupTitle,
                Strings.AskManageHeading(m.FriendlyName.Length > 0 ? m.FriendlyName : m.HardwareId),
                Strings.AskManageBody(ratio, m.Ppi, reference.Ppi));

            config.Monitors[m.StableKey].Manage = manage;
            Log.Info($"'{m.FriendlyName}' ratio {ratio:F3}: managed = {manage}.");
        }

        engine.ReplaceConfig(config);

        // --------------------------------------------------------- the plan

        var plan = BuildPlan(engine);
        if (!plan.HasAnyCorrection)
        {
            Dialogs.Show(Strings.SetupTitle, Strings.NoSecondaryHeading, Strings.NoSecondaryBody,
                commonButtons: Native.TDCBF_OK_BUTTON);
            Finish(engine, taskbarChosen: false);
            return true;
        }

        if (Dialogs.Show(
                Strings.SetupTitle,
                Strings.PlanHeading,
                plan.Summary,
                commonButtons: Native.TDCBF_OK_BUTTON | Native.TDCBF_CANCEL_BUTTON,
                expandedInfo: plan.Limits) != Native.IDOK)
        {
            Log.Info("Setup cancelled at the plan step.");
            return false;
        }

        // ----------------------------------------------------------- options

        config.WindowScaling.Enabled = Dialogs.Ask(
            Strings.SetupTitle, Strings.AskWindowScaling, Strings.AskWindowScalingBody);

        config.Zoom.Enabled = Dialogs.Ask(
            Strings.SetupTitle, Strings.AskZoom, Strings.AskZoomBody,
            expandedInfo: DescribeZoomTargets(engine));

        config.Cursor.Enabled = Dialogs.Ask(
            Strings.SetupTitle, Strings.AskCursor, Strings.AskCursorBody);

        bool hideTaskbar = Dialogs.Ask(
            Strings.SetupTitle, Strings.AskTaskbar, Strings.AskTaskbarBody,
            icon: Native.TD_WARNING_ICON, defaultYes: false);
        config.Taskbar.HideOnSecondaryDisplays = hideTaskbar;

        bool autostart = Dialogs.Ask(
            Strings.SetupTitle, Strings.AskAutostart, Strings.AskAutostartBody);

        engine.ReplaceConfig(config);

        if (autostart) Autostart.Enable(); else Autostart.Disable();

        Finish(engine, hideTaskbar);

        Dialogs.Show(Strings.SetupTitle, Strings.SetupDoneHeading,
            plan.Summary + "\n\n" + FinalNote(engine, autostart),
            commonButtons: Native.TDCBF_OK_BUTTON);

        return true;
    }

    private static void Finish(Engine engine, bool taskbarChosen)
    {
        engine.State.SetupCompleted = true;
        engine.State.SetupVersion = "1.0.0";
        engine.State.SetupDate = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss");

        if (taskbarChosen)
        {
            bool wasShown = TaskbarController.IsShownOnSecondary();
            TaskbarController.Hide(engine.State);
            if (wasShown) TaskbarController.RestartExplorer();
        }
        else if (engine.State.TaskbarBackupCaptured && !TaskbarController.IsShownOnSecondary())
        {
            // The user turned the option back off: put their setting back.
            TaskbarController.Restore(engine.State);
            TaskbarController.RestartExplorer();
        }

        engine.SaveConfig();
        engine.SaveState();
        Log.Info("Setup completed.");
    }

    // ----------------------------------------------------------- text blocks

    private static string DescribeMonitors(List<MonitorInfo> monitors)
    {
        var sb = new StringBuilder();
        foreach (var m in monitors) sb.Append("• ").AppendLine(m.Describe());
        return sb.ToString().TrimEnd();
    }

    private static string Diagnostics(List<MonitorInfo> monitors)
    {
        var sb = new StringBuilder();
        foreach (var m in monitors)
        {
            sb.AppendLine($"{m.FriendlyName} ({m.HardwareId})");
            sb.AppendLine($"    key       {m.StableKey}");
            sb.AppendLine($"    gdi       {m.GdiName}");
            sb.AppendLine($"    pixels    {m.PixelWidth} x {m.PixelHeight}");
            sb.AppendLine($"    physical  {m.WidthMm:F0} x {m.HeightMm:F0} mm ({m.DiagonalInches:F1}\")");
            sb.AppendLine($"    density   {m.Ppi:F2} PPI");
            sb.AppendLine($"    scaling   {m.EffectiveDpi} DPI ({m.ScaleFactor * 100:F0}%)");
            sb.AppendLine();
        }
        return sb.ToString().TrimEnd();
    }

    private sealed record Plan(string Summary, string Limits, bool HasAnyCorrection);

    private static Plan BuildPlan(Engine engine)
    {
        var reference = engine.Reference;
        var sb = new StringBuilder();
        bool any = false;

        sb.AppendLine(Strings.IsFrench
            ? $"Référence : {reference?.Describe()}"
            : $"Reference: {reference?.Describe()}");
        sb.AppendLine();

        foreach (var m in engine.Monitors)
        {
            if (reference is null || ReferenceEquals(m, reference)) continue;

            if (!engine.IsManaged(m))
            {
                sb.AppendLine(Strings.IsFrench
                    ? $"• {m.FriendlyName} : ignoré, aucune correction ne sera appliquée."
                    : $"• {m.FriendlyName}: ignored, no correction will be applied.");
                if (m.Ppi <= 1) sb.AppendLine("    " + Strings.UnknownDensityNote);
                continue;
            }

            double ratio = engine.RelativeScale(m);
            if (Math.Abs(ratio - 1.0) <= 0.01)
            {
                sb.AppendLine(Strings.IsFrench
                    ? $"• {m.FriendlyName} : densité identique, aucune correction nécessaire."
                    : $"• {m.FriendlyName}: same density, no correction needed.");
                continue;
            }

            any = true;
            sb.AppendLine(Strings.IsFrench
                ? $"• {m.FriendlyName} : {m.Ppi:F1} PPI contre {reference.Ppi:F1} PPI → fenêtres et contenu ramenés à {ratio * 100:F1} %."
                : $"• {m.FriendlyName}: {m.Ppi:F1} PPI vs {reference.Ppi:F1} PPI → windows and content brought to {ratio * 100:F1}%.");
        }

        var limits = Strings.IsFrench
            ? "Ce qui ne pourra pas être corrigé, quel que soit l'outil :\n\n"
            + "• la barre des tâches (elle peut seulement être masquée) ;\n"
            + "• l'Explorateur, les boîtes de dialogue, les menus contextuels ;\n"
            + "• la zone de notification et les barres de titre système ;\n"
            + "• les applications sans commande de zoom propre ;\n"
            + "• les jeux en plein écran.\n\n"
            + "Windows n'expose aucun facteur d'échelle inférieur à 100 %. L'API DisplayConfigSetDeviceInfo accepte bien une valeur inférieure, mais le moteur de composition la ramène systématiquement à 100 %. "
            + "Il n'existe donc aucun moyen de réduire l'interface système elle-même sans rééchantillonner l'image, ce qui détruirait la netteté du texte."
            : "What cannot be corrected, by any tool:\n\n"
            + "• the taskbar (it can only be hidden);\n"
            + "• Explorer, dialog boxes, context menus;\n"
            + "• the notification area and system title bars;\n"
            + "• applications without their own zoom command;\n"
            + "• fullscreen games.\n\n"
            + "Windows exposes no scale factor below 100%. DisplayConfigSetDeviceInfo does accept a lower value, but the composition engine clamps it back to 100%. "
            + "There is therefore no way to shrink the system UI itself without resampling the image, which would destroy text sharpness.";

        return new Plan(sb.ToString().TrimEnd(), limits, any);
    }

    private static string DescribeZoomTargets(Engine engine)
    {
        var sb = new StringBuilder();
        sb.AppendLine(Strings.IsFrench
            ? "Applications reconnues et zoom qui sera appliqué :"
            : "Recognised applications and the zoom that will be applied:");
        sb.AppendLine();

        var targets = engine.Monitors
            .Where(m => engine.IsManaged(m) && Math.Abs(engine.RelativeScale(m) - 1.0) > 0.01)
            .ToList();

        foreach (var profile in engine.Config.Zoom.Profiles)
        {
            if (!profile.Enabled) continue;
            sb.AppendLine("  " + (profile.Name.Length > 0 ? profile.Name + ": " : "")
                + string.Join(", ", profile.Processes.Take(6))
                + (profile.Processes.Count > 6 ? ", …" : ""));
            foreach (var m in targets)
            {
                double target = engine.RelativeScale(m);
                int steps = ZoomController.ClosestLadderIndex(profile.Ladder, target);
                double reached = profile.Ladder[Math.Min(steps, profile.Ladder.Count - 1)];
                sb.AppendLine($"      {m.FriendlyName}: {reached * 100:F1}% "
                    + (Strings.IsFrench ? $"(cible {target * 100:F1} %)" : $"(target {target * 100:F1}%)"));
            }
            sb.AppendLine();
        }

        sb.AppendLine(Strings.IsFrench
            ? "Firefox n'est pas dans la liste : ses crans de zoom ne comportent pas 75 %, et le seul réglage qui redimensionne toute son interface (layout.css.devPixelsPerPx) est global à Firefox, donc pas isolable par écran."
            : "Firefox is not in the list: its zoom stops do not include 75%, and the only setting that scales its whole UI (layout.css.devPixelsPerPx) is global to Firefox, so it cannot be applied per display.");

        return sb.ToString().TrimEnd();
    }

    private static string FinalNote(Engine engine, bool autostart)
    {
        var sb = new StringBuilder();
        sb.AppendLine(Strings.IsFrench
            ? $"Panneau de contrôle : icône dans la zone de notification."
            : $"Control panel: notification area icon.");
        sb.AppendLine(Strings.IsFrench
            ? $"Arrêt d'urgence : {engine.Config.PanicHotkey}"
            : $"Emergency stop: {engine.Config.PanicHotkey}");
        sb.AppendLine(Strings.IsFrench
            ? $"Configuration et journaux : {Paths.Root}"
            : $"Config and logs: {Paths.Root}");
        if (autostart)
            sb.AppendLine(Strings.IsFrench
                ? "Démarrage automatique activé."
                : "Autostart enabled.");
        return sb.ToString().TrimEnd();
    }
}
