namespace MultiDeck;

/// <summary>
/// Minimal two-language string table. Picked from the Windows UI language
/// unless the config forces one, so the tool reads naturally for the French
/// author and for everyone else.
/// </summary>
internal static class Strings
{
    private static bool _fr;

    public static void Init(string configured)
    {
        _fr = configured.ToLowerInvariant() switch
        {
            "fr" => true,
            "en" => false,
            _ => (Native.GetUserDefaultUILanguage() & 0x3FF) == 0x0C, // LANG_FRENCH
        };
    }

    public static bool IsFrench => _fr;

    private static string S(string en, string fr) => _fr ? fr : en;

    // ---------------------------------------------------------------- common

    public static string AppName => "Multi-Deck";

    public static string TooltipActive => S(
        "Multi-Deck — active",
        "Multi-Deck — actif");

    public static string TooltipPaused => S(
        "Multi-Deck — paused",
        "Multi-Deck — en pause");

    // ------------------------------------------------------------- tray menu

    public static string MenuEnabled => S("Corrections enabled", "Corrections activées");
    public static string MenuWindowScaling => S("Resize windows across displays", "Redimensionner les fenêtres entre écrans");
    public static string MenuDragPreview => S("    Show destination outline while dragging", "    Afficher le contour de destination pendant le glissement");
    public static string MenuZoom => S("Auto-zoom applications", "Zoom automatique des applications");
    public static string MenuCursor => S("Shrink cursor on low-density displays", "Réduire le curseur sur les écrans peu denses");
    public static string MenuSetup => S("Run setup again…", "Relancer la configuration…");
    public static string MenuOpenConfig => S("Open config folder", "Ouvrir le dossier de configuration");
    public static string MenuReloadConfig => S("Reload configuration from disk", "Recharger la configuration depuis le disque");
    public static string ReloadedTitle => S("Configuration reloaded", "Configuration rechargée");
    public static string MenuOpenLog => S("Open today's log", "Ouvrir le journal du jour");
    public static string MenuRestoreCursors => S("Restore system cursors", "Restaurer les curseurs système");
    public static string MenuAutostart => S("Start with Windows", "Démarrer avec Windows");
    public static string MenuAbout => S("About / diagnostics…", "À propos / diagnostic…");
    public static string MenuExit => S("Exit", "Quitter");

    // ---------------------------------------------------------------- wizard

    public static string SetupTitle => S("Multi-Deck setup", "Configuration de Multi-Deck");

    public static string WelcomeHeading => S(
        "Displays detected",
        "Écrans détectés");

    public static string WelcomeIntro => S(
        "Multi-Deck makes windows and applications keep the same apparent physical size when you move them between displays of different pixel densities.\n\n"
      + "Windows cannot scale a display below 100%, so this cannot be fixed globally. Multi-Deck corrects what can be corrected, natively and without resampling.",
        "Multi-Deck fait en sorte que les fenêtres et les applications gardent la même taille physique apparente quand tu les déplaces entre des écrans de densités différentes.\n\n"
      + "Windows ne sait pas descendre un écran sous 100 %, ce problème n'est donc pas corrigeable globalement. Multi-Deck corrige ce qui peut l'être, en rendu natif et sans rééchantillonnage.");

    public static string ChooseReferenceHeading => S(
        "Which display should be the reference?",
        "Quel écran sert de référence ?");

    public static string ChooseReferenceBody => S(
        "Every other display is corrected to match this one. Pick the display whose current element size you are happy with.",
        "Tous les autres écrans seront corrigés pour lui ressembler. Choisis l'écran dont la taille actuelle des éléments te convient.");

    public static string PlanHeading => S(
        "Correction plan",
        "Plan de correction");

    public static string AskManageHeading(string monitor) => S(
        $"Correct \"{monitor}\"?",
        $"Corriger « {monitor} » ?");

    public static string AskManageBody(double ratio, double ppi, double referencePpi) => S(
        $"This display is {ppi:F0} PPI against {referencePpi:F0} PPI on the reference, so windows moved onto it would be resized to {ratio * 100:F0}% of their pixel size.\n\n"
      + "Answer No to leave this display completely alone.",
        $"Cet écran fait {ppi:F0} PPI contre {referencePpi:F0} PPI sur la référence : les fenêtres qui y arrivent seraient redimensionnées à {ratio * 100:F0} % de leur taille en pixels.\n\n"
      + "Réponds Non pour ne jamais toucher à cet écran.");

    public static string UnknownDensityNote => S(
        "Its physical size could not be read from the EDID, so no reliable ratio can be computed. Multi-Deck will leave it alone.",
        "Sa taille physique n'a pas pu être lue dans l'EDID, aucun rapport fiable ne peut être calculé. Multi-Deck n'y touchera pas.");

    public static string AskWindowScaling => S(
        "Resize windows when they move between displays?",
        "Redimensionner les fenêtres lors d'un changement d'écran ?");

    public static string AskWindowScalingBody => S(
        "A window dragged to a lower-density display keeps its pixel size, so it physically grows. Multi-Deck rescales it so it occupies the same physical area.",
        "Une fenêtre déplacée vers un écran moins dense garde sa taille en pixels, donc elle grandit physiquement. Multi-Deck la redimensionne pour qu'elle occupe la même surface physique.");

    public static string AskZoom => S(
        "Automatically zoom applications?",
        "Zoomer automatiquement les applications ?");

    public static string AskZoomBody => S(
        "For browsers, Electron apps, VS Code and Windows Terminal, Multi-Deck sends the application's own zoom shortcut so its content is re-rendered natively at the right size — sharp, not resampled.\n\n"
      + "This synthesizes keystrokes into the focused window. It only fires right after you release a window on another display, but it is the one mechanism here that can misfire.",
        "Pour les navigateurs, les applications Electron, VS Code et Windows Terminal, Multi-Deck envoie le raccourci de zoom propre à l'application, dont le contenu est alors rendu nativement à la bonne taille — net, sans rééchantillonnage.\n\n"
      + "Cela synthétise des frappes clavier vers la fenêtre active. Ça ne se déclenche qu'au relâchement d'une fenêtre sur un autre écran, mais c'est le seul mécanisme ici qui peut se déclencher à contretemps.");

    public static string AskCursor => S(
        "Shrink the mouse pointer on lower-density displays?",
        "Réduire le pointeur de la souris sur les écrans moins denses ?");

    public static string AskCursorBody => S(
        "Windows refuses any cursor smaller than 32 pixels, so Multi-Deck swaps in a scaled-down copy of your cursor set while the pointer is on the smaller-density display. The shape is downscaled, so it looks very slightly softer.",
        "Windows refuse tout curseur inférieur à 32 pixels. Multi-Deck substitue donc une copie réduite de ton jeu de curseurs tant que le pointeur est sur l'écran le moins dense. La forme est redimensionnée, elle paraît donc très légèrement moins nette.");

    public static string AskTaskbar => S(
        "Hide the taskbar on secondary displays?",
        "Masquer la barre des tâches sur les écrans secondaires ?");

    public static string AskTaskbarBody => S(
        "The taskbar cannot be rendered below 100% by any means. Hiding it on secondary displays removes the most visible size mismatch.\n\n"
      + "Applying this restarts Windows Explorer, which takes about two seconds. Your previous setting is saved and restored on uninstall.",
        "La barre des tâches ne peut être rendue sous 100 % par aucun moyen. La masquer sur les écrans secondaires supprime l'écart de taille le plus visible.\n\n"
      + "L'application redémarre l'Explorateur Windows, ce qui prend environ deux secondes. Ton réglage précédent est sauvegardé et restauré à la désinstallation.");

    public static string AskAutostart => S(
        "Start Multi-Deck with Windows?",
        "Démarrer Multi-Deck avec Windows ?");

    public static string AskAutostartBody => S(
        "Adds a per-user entry under HKCU\\...\\Run. No service, no scheduled task, no administrator rights. Removed cleanly by --uninstall.",
        "Ajoute une entrée par utilisateur sous HKCU\\...\\Run. Aucun service, aucune tâche planifiée, aucun droit administrateur. Retirée proprement par --uninstall.");

    public static string Yes => S("Yes", "Oui");
    public static string No => S("No", "Non");

    public static string SetupDoneHeading => S("Multi-Deck is running", "Multi-Deck est actif");

    public static string SetupCancelled => S(
        "Setup cancelled. Multi-Deck will stay idle until you run it again.",
        "Configuration annulée. Multi-Deck restera inactif jusqu'à ce que tu la relances.");

    public static string NoSecondaryHeading => S(
        "Nothing to correct",
        "Rien à corriger");

    public static string NoSecondaryBody => S(
        "Only one usable display was found, or every display already has the same pixel density. Multi-Deck has nothing to do here.\n\n"
      + "It will pick things up automatically if you connect another display.",
        "Un seul écran exploitable a été trouvé, ou tous les écrans ont déjà la même densité de pixels. Multi-Deck n'a rien à faire ici.\n\n"
      + "Il prendra le relais automatiquement si tu branches un autre écran.");

    // --------------------------------------------------------- notifications

    public static string PanicTitle => S("Multi-Deck stopped", "Multi-Deck arrêté");

    public static string PanicBody => S(
        "All corrections are disabled and system cursors have been restored.",
        "Toutes les corrections sont désactivées et les curseurs système ont été restaurés.");

    public static string ResumedTitle => S("Multi-Deck resumed", "Multi-Deck réactivé");

    // ------------------------------------------------------------------- CLI

    public static string CliUsage => S(
@"Multi-Deck — visual parity between displays of different pixel densities.

Usage:
  MultiDeck.exe                 Run the agent (starts setup on first launch)
  MultiDeck.exe --setup         Re-run the setup wizard
  MultiDeck.exe --install       Register autostart for the current user
  MultiDeck.exe --uninstall     Remove autostart, restore everything it changed
  MultiDeck.exe --restore       Restore system cursors and taskbar, keep config
  MultiDeck.exe --status        Print detected displays and current settings
  MultiDeck.exe --diagnose      Write a full diagnostics file for a bug report
  MultiDeck.exe --help          Show this help",
@"Multi-Deck — parité visuelle entre écrans de densités différentes.

Utilisation :
  MultiDeck.exe                 Lance l'agent (configuration au premier démarrage)
  MultiDeck.exe --setup         Relance l'assistant de configuration
  MultiDeck.exe --install       Enregistre le démarrage automatique
  MultiDeck.exe --uninstall     Retire le démarrage auto et restaure tout
  MultiDeck.exe --restore       Restaure curseurs et barre des tâches
  MultiDeck.exe --status        Affiche les écrans détectés et les réglages
  MultiDeck.exe --diagnose      Écrit un fichier de diagnostic complet
  MultiDeck.exe --help          Affiche cette aide");
}
