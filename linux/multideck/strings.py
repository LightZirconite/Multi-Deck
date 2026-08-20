"""Bilingual (EN/FR) user-facing strings, port of Strings.cs.

Language comes from config ("auto" resolves through the locale). Anything
not meant for the user's eyes (log lines, exceptions) stays in English.
"""

from __future__ import annotations

import locale
import os

_STRINGS = {
    "en": {
        "status.header": "Multi-Deck {version} — display density report",
        "status.setup_done": "Setup: completed {date}",
        "status.setup_missing": "Setup: not completed yet (run --setup, or just start the agent and the wizard will open)",
        "status.reference": "Reference display: {description}",
        "status.no_reference": "Reference display: none (no usable output detected)",
        "status.no_outputs": "No connected outputs detected (is kscreen-doctor available?)",
        "status.col_connector": "Connector",
        "status.col_model": "Model",
        "status.col_resolution": "Resolution",
        "status.col_physical": "Physical",
        "status.col_ppi": "PPI",
        "status.col_ratio": "Ratio",
        "status.col_target": "Target",
        "status.col_current": "Current",
        "status.col_managed": "Managed",
        "status.col_state": "State",
        "status.unknown": "?",
        "status.yes": "yes",
        "status.no": "no",
        "status.enabled": "enabled",
        "status.disabled": "disabled",
        "status.reference_tag": "reference",
        "status.work_yes": "Work to do: yes — {changes}",
        "status.work_no": "Work to do: no — every managed enabled output already sits at its target scale.",
        "status.scale_change": "{name} {current:.2f} -> {target:.2f}",
        "restore.empty": "Nothing to restore: no original scales have been recorded yet.",
        "restore.up_to_date": "Every recorded original scale is already in effect; nothing to restore.",
        "restore.dry_run": "Dry run — would restore: {changes}",
        "restore.done": "Restored original scales: {changes}",
        "restore.change": "{name} -> {scale:.2f}",
        "apply.nothing": "Nothing to apply: every target scale is already in effect.",
        "apply.dry_run": "Dry run — would execute: {command}",
        "apply.done": "Applied scales: {changes}",
        "apply.change": "{name} {current:.2f} -> {target:.2f}",
        "apply.failed": "Scale application failed: {error}",
        "daemon.already_running": "Multi-Deck is already running (lock: {path}). Nothing to do.",
        "daemon.lock_error": "Could not open the lock file {path}: {error}",
        "tray.enabled": "Corrections enabled",
        "tray.zoom": "Auto-zoom applications",
        "tray.x11": "Resize X11 windows across displays",
        "tray.autostart": "Start with Linux",
        "tray.setup": "Run setup again…",
        "tray.open_config": "Open config folder",
        "tray.open_log": "Open today's log",
        "tray.about": "About / diagnostics…",
        "tray.about_text": "Multi-Deck {version}\n\nConfig: {config}\nState: {state}\nLogs: {logs}",
        "tray.exit": "Exit",
        "wizard.title": "Multi-Deck setup",
        "wizard.overview": "Multi-Deck keeps windows the same physical size across displays of different pixel density.\n\nDetected displays:\n{displays}",
        "wizard.pick_reference": "Which display has the right apparent size? Everything else will be corrected to match it.",
        "wizard.manage_display": "Correct this display?\n\n{description}",
        "wizard.feat_scales": "Apply per-output display scales automatically (recommended — this is what makes every app look right, natively)?",
        "wizard.feat_x11": "Resize legacy X11 windows when they cross displays?",
        "wizard.feat_zoom": "Auto-zoom applications (sends their own zoom keystrokes after a display change)?",
        "wizard.feat_autostart": "Start Multi-Deck automatically when you log in?",
        "wizard.ratio": "ratio",
        "wizard.ppi_unknown": "PPI unknown",
        "wizard.cancelled": "Setup cancelled; nothing was written.",
        "wizard.done": "Setup completed.",
        "install.deployed": "Package deployed to {path}",
        "install.failed": "Step failed: {error}",
        "install.kwin_script": "KWin script: {detail}",
        "install.autostart": "Autostart entry: {path}",
        "install.done": "Installation complete. Start the agent with: multideck-run (or log out/in).",
        "install.done_with_errors": "Installation finished with errors — see the log.",
        "uninstall.not_running": "Agent is not running.",
        "uninstall.would_stop": "Dry run — would stop the agent (pid {pid}).",
        "uninstall.stopped": "Agent stopped (pid {pid}).",
        "uninstall.would_remove": "Dry run — would remove {path}",
        "uninstall.autostart_removed": "Autostart entry removed.",
        "uninstall.kwin_removed": "KWin script disabled and removed.",
        "uninstall.restored": "Original scales restored",
        "uninstall.would_restore": "Dry run — would restore original scales",
        "uninstall.removed": "Removed {path}",
        "uninstall.done": "Uninstall complete.",
        "diagnose.written": "Diagnostics written to {path}",
        "error.kscreen": "kscreen-doctor failed: {error}",
        "cli.unknown_verb": "Unknown verb: {verb}",
        "cli.help": """Multi-Deck for Linux/KDE — per-display density correction.

Usage: python3 -m multideck [verb] [options]

With no verb, runs the resident agent (topology watcher + D-Bus service).

Verbs:
  (none)        Run the resident agent.
  --status      Show detected displays, densities, ratios and target scales.
  --setup       Run the first-run setup wizard again.
  --install     Deploy to ~/.local/share/Multi-Deck/bin, install and enable
                the KWin script, register autostart.
  --apply       Apply the computed target scales now (manual path; the
                originals are saved to state.json first).
  --restore     Reapply the original scales saved in state.json.
  --uninstall   Stop the agent, restore original scales, remove the KWin
                script and the autostart entry.
  --purge       --uninstall plus delete config, state and logs.
  --diagnose    Write a Markdown diagnostics report under
                ~/.local/share/Multi-Deck/.
  --help        Show this help.

Options:
  --dry-run     Print what would be done without changing anything
                (--apply, --restore, --uninstall).
""",
    },
    "fr": {
        "status.header": "Multi-Deck {version} — rapport de densité des écrans",
        "status.setup_done": "Configuration : terminée le {date}",
        "status.setup_missing": "Configuration : pas encore effectuée (lancez --setup, ou démarrez l'agent et l'assistant s'ouvrira)",
        "status.reference": "Écran de référence : {description}",
        "status.no_reference": "Écran de référence : aucun (aucune sortie exploitable détectée)",
        "status.no_outputs": "Aucune sortie connectée détectée (kscreen-doctor est-il disponible ?)",
        "status.col_connector": "Connecteur",
        "status.col_model": "Modèle",
        "status.col_resolution": "Résolution",
        "status.col_physical": "Physique",
        "status.col_ppi": "PPP",
        "status.col_ratio": "Ratio",
        "status.col_target": "Cible",
        "status.col_current": "Actuelle",
        "status.col_managed": "Géré",
        "status.col_state": "État",
        "status.unknown": "?",
        "status.yes": "oui",
        "status.no": "non",
        "status.enabled": "activé",
        "status.disabled": "désactivé",
        "status.reference_tag": "référence",
        "status.work_yes": "Travail à faire : oui — {changes}",
        "status.work_no": "Travail à faire : non — chaque sortie gérée et activée est déjà à son échelle cible.",
        "status.scale_change": "{name} {current:.2f} -> {target:.2f}",
        "restore.empty": "Rien à restaurer : aucune échelle d'origine n'a encore été enregistrée.",
        "restore.up_to_date": "Toutes les échelles d'origine enregistrées sont déjà en vigueur ; rien à restaurer.",
        "restore.dry_run": "Essai à blanc — restauration prévue : {changes}",
        "restore.done": "Échelles d'origine restaurées : {changes}",
        "restore.change": "{name} -> {scale:.2f}",
        "apply.nothing": "Rien à appliquer : chaque échelle cible est déjà en vigueur.",
        "apply.dry_run": "Essai à blanc — commande prévue : {command}",
        "apply.done": "Échelles appliquées : {changes}",
        "apply.change": "{name} {current:.2f} -> {target:.2f}",
        "apply.failed": "L'application des échelles a échoué : {error}",
        "daemon.already_running": "Multi-Deck est déjà en cours d'exécution (verrou : {path}). Rien à faire.",
        "daemon.lock_error": "Impossible d'ouvrir le fichier verrou {path} : {error}",
        "tray.enabled": "Corrections activées",
        "tray.zoom": "Zoom automatique des applications",
        "tray.x11": "Redimensionner les fenêtres X11 entre écrans",
        "tray.autostart": "Démarrer avec Linux",
        "tray.setup": "Relancer la configuration…",
        "tray.open_config": "Ouvrir le dossier de configuration",
        "tray.open_log": "Ouvrir le journal du jour",
        "tray.about": "À propos / diagnostic…",
        "tray.about_text": "Multi-Deck {version}\n\nConfiguration : {config}\nÉtat : {state}\nJournaux : {logs}",
        "tray.exit": "Quitter",
        "wizard.title": "Configuration de Multi-Deck",
        "wizard.overview": "Multi-Deck conserve la taille physique des fenêtres entre des écrans de densités différentes.\n\nÉcrans détectés :\n{displays}",
        "wizard.pick_reference": "Quel écran a la bonne taille apparente ? Tous les autres seront corrigés pour s'y aligner.",
        "wizard.manage_display": "Corriger cet écran ?\n\n{description}",
        "wizard.feat_scales": "Appliquer automatiquement une échelle par écran (recommandé — c'est ce qui rend chaque application correcte, nativement) ?",
        "wizard.feat_x11": "Redimensionner les fenêtres X11 héritées lorsqu'elles changent d'écran ?",
        "wizard.feat_zoom": "Zoom automatique des applications (envoie leurs propres raccourcis de zoom après un changement d'écran) ?",
        "wizard.feat_autostart": "Démarrer Multi-Deck automatiquement à l'ouverture de session ?",
        "wizard.ratio": "ratio",
        "wizard.ppi_unknown": "PPP inconnu",
        "wizard.cancelled": "Configuration annulée ; rien n'a été écrit.",
        "wizard.done": "Configuration terminée.",
        "install.deployed": "Paquet déployé dans {path}",
        "install.failed": "Étape en échec : {error}",
        "install.kwin_script": "Script KWin : {detail}",
        "install.autostart": "Entrée de démarrage automatique : {path}",
        "install.done": "Installation terminée. Lancez l'agent avec : multideck-run (ou reconnectez-vous).",
        "install.done_with_errors": "Installation terminée avec des erreurs — voir le journal.",
        "uninstall.not_running": "L'agent n'est pas en cours d'exécution.",
        "uninstall.would_stop": "Essai à blanc — arrêterait l'agent (pid {pid}).",
        "uninstall.stopped": "Agent arrêté (pid {pid}).",
        "uninstall.would_remove": "Essai à blanc — supprimerait {path}",
        "uninstall.autostart_removed": "Entrée de démarrage automatique supprimée.",
        "uninstall.kwin_removed": "Script KWin désactivé et supprimé.",
        "uninstall.restored": "Échelles d'origine restaurées",
        "uninstall.would_restore": "Essai à blanc — restaurerait les échelles d'origine",
        "uninstall.removed": "{path} supprimé",
        "uninstall.done": "Désinstallation terminée.",
        "diagnose.written": "Diagnostic écrit dans {path}",
        "error.kscreen": "kscreen-doctor a échoué : {error}",
        "cli.unknown_verb": "Verbe inconnu : {verb}",
        "cli.help": """Multi-Deck pour Linux/KDE — correction de densité par écran.

Usage : python3 -m multideck [verbe] [options]

Sans verbe, lance l'agent résident (surveillance de la topologie + service D-Bus).

Verbes :
  (aucun)       Lance l'agent résident.
  --status      Affiche les écrans détectés, densités, ratios et échelles cibles.
  --setup       Relance l'assistant de premier lancement.
  --install     Déploie dans ~/.local/share/Multi-Deck/bin, installe et
                active le script KWin, enregistre le démarrage automatique.
  --apply       Applique les échelles cibles calculées maintenant (chemin
                manuel ; les échelles d'origine sont d'abord enregistrées
                dans state.json).
  --restore     Réapplique les échelles d'origine enregistrées dans state.json.
  --uninstall   Arrête l'agent, restaure les échelles d'origine, supprime le
                script KWin et l'entrée de démarrage automatique.
  --purge       --uninstall plus la suppression de la configuration, de
                l'état et des journaux.
  --diagnose    Écrit un rapport de diagnostic Markdown dans
                ~/.local/share/Multi-Deck/.
  --help        Affiche cette aide.

Options :
  --dry-run     Affiche ce qui serait fait sans rien modifier
                (--apply, --restore, --uninstall).
""",
    },
}

_lang = "en"


def configure(language: str = "auto") -> None:
    global _lang
    lang = (language or "auto").lower()
    if lang not in _STRINGS:
        # "auto" (or anything unrecognised): follow the process locale.
        candidate = ""
        try:
            candidate = locale.getlocale()[0] or ""
        except ValueError:
            pass  # exotic locale setting; fall through to the environment
        if not candidate:
            candidate = os.environ.get("LANG", "")
        lang = "fr" if candidate.lower().startswith("fr") else "en"
    _lang = lang


def t(key: str, **kwargs) -> str:
    text = _STRINGS.get(_lang, {}).get(key) or _STRINGS["en"].get(key) or key
    return text.format(**kwargs) if kwargs else text
