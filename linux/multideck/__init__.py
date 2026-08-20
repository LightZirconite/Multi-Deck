"""Multi-Deck for Linux/KDE — corrects apparent size differences between
displays of different pixel densities by deriving per-output scales from EDID.

Port of the Windows Multi-Deck agent (see src/MultiDeck). Same hard rules:
no elevation, no network, nothing hard-coded about specific hardware, and
system state (per-output scales) must always be restorable.
"""

__version__ = "0.1.0"
