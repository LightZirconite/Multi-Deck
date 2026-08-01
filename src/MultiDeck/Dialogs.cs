using System.Runtime.InteropServices;

namespace MultiDeck;

/// <summary>
/// Thin wrapper over TaskDialogIndirect. Native Windows dialogs give the setup
/// wizard a real UI without pulling in WinForms or WPF, which NativeAOT would
/// not accept anyway.
/// </summary>
internal static class Dialogs
{
    internal readonly record struct Choice(int Id, string Text);

    /// <summary>User dismissed the dialog rather than choosing anything.</summary>
    public const int Cancelled = Native.IDCANCEL;

    public static int Show(
        string title,
        string heading,
        string content,
        IReadOnlyList<Choice>? commandLinks = null,
        IReadOnlyList<Choice>? radioButtons = null,
        uint commonButtons = 0,
        IntPtr icon = default,
        string? expandedInfo = null,
        int defaultRadio = 0)
    {
        return ShowCore(title, heading, content, commandLinks, radioButtons,
            commonButtons, icon, expandedInfo, defaultRadio, out _);
    }

    public static int ShowWithRadio(
        string title,
        string heading,
        string content,
        IReadOnlyList<Choice> radioButtons,
        out int selectedRadio,
        uint commonButtons = Native.TDCBF_OK_BUTTON | Native.TDCBF_CANCEL_BUTTON,
        IntPtr icon = default,
        string? expandedInfo = null,
        int defaultRadio = 0)
    {
        return ShowCore(title, heading, content, null, radioButtons,
            commonButtons, icon, expandedInfo, defaultRadio, out selectedRadio);
    }

    /// <summary>Yes / No question. Returns true for Yes; Cancel counts as No.</summary>
    public static bool Ask(string title, string heading, string content,
        IntPtr icon = default, string? expandedInfo = null, bool defaultYes = true)
    {
        var links = new[]
        {
            new Choice(Native.IDYES, Strings.Yes),
            new Choice(Native.IDNO, Strings.No),
        };
        var result = ShowCore(title, heading, content,
            defaultYes ? links : new[] { links[1], links[0] },
            null, Native.TDCBF_CANCEL_BUTTON, icon, expandedInfo, 0, out _);
        return result == Native.IDYES;
    }

    private static int ShowCore(
        string title, string heading, string content,
        IReadOnlyList<Choice>? commandLinks,
        IReadOnlyList<Choice>? radioButtons,
        uint commonButtons,
        IntPtr icon,
        string? expandedInfo,
        int defaultRadio,
        out int selectedRadio)
    {
        selectedRadio = 0;
        var allocations = new List<IntPtr>();

        IntPtr Str(string? s)
        {
            if (s is null) return IntPtr.Zero;
            var p = Marshal.StringToHGlobalUni(s);
            allocations.Add(p);
            return p;
        }

        IntPtr Buttons(IReadOnlyList<Choice>? items, out uint count)
        {
            count = items is null ? 0u : (uint)items.Count;
            if (items is null || items.Count == 0) return IntPtr.Zero;

            int stride = Marshal.SizeOf<Native.TASKDIALOG_BUTTON>();
            var block = Marshal.AllocHGlobal(stride * items.Count);
            allocations.Add(block);
            for (int i = 0; i < items.Count; i++)
            {
                var b = new Native.TASKDIALOG_BUTTON
                {
                    nButtonID = items[i].Id,
                    pszButtonText = Str(items[i].Text),
                };
                Marshal.StructureToPtr(b, block + i * stride, false);
            }
            return block;
        }

        try
        {
            uint flags = Native.TDF_ALLOW_DIALOG_CANCELLATION | Native.TDF_SIZE_TO_CONTENT;
            if (commandLinks is { Count: > 0 }) flags |= Native.TDF_USE_COMMAND_LINKS;
            if (expandedInfo is not null) flags |= Native.TDF_EXPAND_FOOTER_AREA;

            var config = new Native.TASKDIALOGCONFIG
            {
                cbSize = (uint)Marshal.SizeOf<Native.TASKDIALOGCONFIG>(),
                hwndParent = IntPtr.Zero,
                hInstance = IntPtr.Zero,
                dwFlags = flags,
                dwCommonButtons = commonButtons,
                pszWindowTitle = Str(title),
                hMainIcon = icon == IntPtr.Zero ? Native.TD_INFORMATION_ICON : icon,
                pszMainInstruction = Str(heading),
                pszContent = Str(content),
                pButtons = Buttons(commandLinks, out uint cButtons),
                nDefaultButton = 0,
                pRadioButtons = Buttons(radioButtons, out uint cRadios),
                nDefaultRadioButton = defaultRadio,
                pszExpandedInformation = Str(expandedInfo),
                cxWidth = 0,
            };
            config.cButtons = cButtons;
            config.cRadioButtons = cRadios;

            Native.TaskDialogIndirect(ref config, out int button, out int radio, out _);
            selectedRadio = radio;
            return button;
        }
        catch (Exception ex)
        {
            Log.Error("TaskDialog failed.", ex);
            return Cancelled;
        }
        finally
        {
            foreach (var p in allocations) Marshal.FreeHGlobal(p);
        }
    }
}
