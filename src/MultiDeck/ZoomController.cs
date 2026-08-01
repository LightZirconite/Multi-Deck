using System.Diagnostics;

namespace MultiDeck;

/// <summary>
/// Drives each application's own zoom command so its content is re-rendered
/// natively at the corrected size.
///
/// This is the only part of Multi-Deck that produces genuinely sharp text at
/// the target size: the application rasterises at the final size instead of
/// anything being resampled. It is also the only part that synthesizes input,
/// so it is deliberately conservative — it fires once, right after a window
/// lands on another display, and aborts the moment focus moves elsewhere.
/// </summary>
internal sealed class ZoomController
{
    private readonly Engine _engine;
    private readonly Dictionary<IntPtr, long> _cooldown = new();

    public ZoomController(Engine engine) => _engine = engine;

    public void OnTransition(Transition t)
    {
        var opts = _engine.Config.Zoom;
        if (!_engine.Active || !_engine.Config.Enabled || !opts.Enabled) return;
        if (t.ProcessName.Length == 0) return;

        var profile = FindProfile(opts, t.ProcessName);
        if (profile is null) return;

        var now = Stopwatch.GetTimestamp();
        if (_cooldown.TryGetValue(t.Window, out var until) && now < until) return;
        _cooldown[t.Window] = now + (long)(opts.CooldownMs / 1000.0 * Stopwatch.Frequency);
        if (_cooldown.Count > 128) PruneCooldowns(now);

        double target = _engine.RelativeScale(t.To);
        int steps = ClosestLadderIndex(profile.Ladder, target);

        if (!TryParse(profile.ResetKey, out var reset))
        {
            Log.Warn($"Zoom profile for '{t.ProcessName}': unparsable resetKey '{profile.ResetKey}'.");
            return;
        }
        if (steps > 0 && !TryParse(profile.StepDownKey, out _))
        {
            Log.Warn($"Zoom profile for '{t.ProcessName}': unparsable stepDownKey '{profile.StepDownKey}'.");
            return;
        }
        TryParse(profile.StepDownKey, out var step);

        double reached = steps < profile.Ladder.Count ? profile.Ladder[steps] : target;
        Log.Info($"Zoom '{t.ProcessName}' on {t.To.FriendlyName}: target={target:F3}, " +
                 $"ladder match={reached:F3} ({steps} step(s) after reset).");

        var hwnd = t.Window;
        int delay = Math.Max(10, opts.KeyDelayMs);

        _ = Task.Run(async () =>
        {
            try
            {
                // Let the drag finish and focus settle before touching the keyboard.
                await Task.Delay(140).ConfigureAwait(false);

                if (!SafeToSend(hwnd)) { Log.Debug("Zoom aborted: window is no longer the focused foreground window."); return; }
                Send(reset);

                for (int i = 0; i < steps; i++)
                {
                    await Task.Delay(delay).ConfigureAwait(false);
                    if (!SafeToSend(hwnd)) { Log.Debug("Zoom aborted mid-sequence: focus changed."); return; }
                    Send(step);
                }
            }
            catch (Exception ex)
            {
                Log.Error("Zoom sequence failed.", ex);
            }
        });
    }

    public void Forget(IntPtr hwnd) => _cooldown.Remove(hwnd);

    public void Reset() => _cooldown.Clear();

    private void PruneCooldowns(long now)
    {
        var stale = _cooldown.Where(kv => kv.Value < now).Select(kv => kv.Key).ToList();
        foreach (var k in stale) _cooldown.Remove(k);
    }

    private static ZoomProfile? FindProfile(ZoomOptions opts, string processName)
    {
        foreach (var p in opts.Profiles)
        {
            if (!p.Enabled) continue;
            foreach (var name in p.Processes)
                if (string.Equals(name, processName, StringComparison.OrdinalIgnoreCase))
                    return p;
        }
        return null;
    }

    /// <summary>
    /// Picks the number of step-downs whose resulting zoom factor is closest to
    /// the display's correction ratio. This is what lets one profile serve any
    /// monitor combination instead of hard-coding "press minus three times".
    /// </summary>
    internal static int ClosestLadderIndex(List<double> ladder, double target)
    {
        if (ladder.Count == 0) return 0;
        int best = 0;
        double bestDelta = double.MaxValue;
        for (int i = 0; i < ladder.Count; i++)
        {
            double d = Math.Abs(ladder[i] - target);
            if (d < bestDelta) { bestDelta = d; best = i; }
        }
        return best;
    }

    /// <summary>
    /// Refuses to type into anything but the window we just moved, and never
    /// while the user is physically holding a modifier.
    /// </summary>
    private static bool SafeToSend(IntPtr hwnd)
    {
        if (!Native.IsWindow(hwnd)) return false;
        if (Native.GetForegroundWindow() != hwnd) return false;
        if ((Native.GetAsyncKeyState(Native.VK_CONTROL) & 0x8000) != 0) return false;
        if ((Native.GetAsyncKeyState(Native.VK_MENU) & 0x8000) != 0) return false;
        if ((Native.GetAsyncKeyState(Native.VK_SHIFT) & 0x8000) != 0) return false;
        return true;
    }

    // ------------------------------------------------------------ keystrokes

    internal readonly record struct Chord(ushort[] Modifiers, ushort Key);

    internal static bool TryParse(string spec, out Chord chord)
    {
        chord = default;
        if (string.IsNullOrWhiteSpace(spec)) return false;

        var mods = new List<ushort>();
        ushort key = 0;

        foreach (var raw in spec.Split('+', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
        {
            switch (raw.ToLowerInvariant())
            {
                case "ctrl" or "control": mods.Add(Native.VK_CONTROL); continue;
                case "shift": mods.Add(Native.VK_SHIFT); continue;
                case "alt": mods.Add(Native.VK_MENU); continue;
            }

            if (!TryParseKey(raw, out key)) return false;
        }

        if (key == 0) return false;
        chord = new Chord(mods.ToArray(), key);
        return true;
    }

    private static bool TryParseKey(string token, out ushort vk)
    {
        var t = token.ToLowerInvariant();
        vk = t switch
        {
            "minus" or "-" => Native.VK_OEM_MINUS,
            "plus" or "=" or "equals" => Native.VK_OEM_PLUS,
            "subtract" => Native.VK_SUBTRACT,
            "add" => Native.VK_ADD,
            "numpad0" => Native.VK_NUMPAD0,
            _ => 0,
        };
        if (vk != 0) return true;

        if (t.Length == 1 && t[0] >= '0' && t[0] <= '9') { vk = (ushort)(Native.VK_0 + (t[0] - '0')); return true; }
        if (t.Length == 1 && t[0] >= 'a' && t[0] <= 'z') { vk = (ushort)(0x41 + (t[0] - 'a')); return true; }
        return false;
    }

    private static void Send(Chord chord)
    {
        var list = new List<Native.INPUT>(chord.Modifiers.Length * 2 + 2);
        foreach (var m in chord.Modifiers) list.Add(Key(m, false));
        list.Add(Key(chord.Key, false));
        list.Add(Key(chord.Key, true));
        for (int i = chord.Modifiers.Length - 1; i >= 0; i--) list.Add(Key(chord.Modifiers[i], true));

        var array = list.ToArray();
        uint sent = Native.SendInput((uint)array.Length, array, System.Runtime.InteropServices.Marshal.SizeOf<Native.INPUT>());
        if (sent != array.Length)
            Log.Warn($"SendInput delivered {sent}/{array.Length} events.");
    }

    private static Native.INPUT Key(ushort vk, bool up) => new()
    {
        type = Native.INPUT_KEYBOARD,
        u = new Native.INPUTUNION
        {
            ki = new Native.KEYBDINPUT
            {
                wVk = vk,
                wScan = 0,
                dwFlags = up ? Native.KEYEVENTF_KEYUP : 0,
                time = 0,
                dwExtraInfo = IntPtr.Zero,
            },
        },
    };
}
