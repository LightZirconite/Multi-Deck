"""EDID enumeration and parsing via sysfs, port of the EDID half of
Displays.cs.

The kernel exposes one blob per connector at /sys/class/drm/card*-*/edid.
Note: stat() reports size 0 for these files but reading yields the real
payload — always read fully, never trust the size.

All plausibility checks are ported 1:1 from Displays.cs.ApplyEdid, because
they encode real hardware behaviour (the Steam Deck panel being the
documented case): coarse centimetres from bytes 21-22, fine millimetres from
bytes 66-68 only when the first descriptor is a detailed timing descriptor,
fine must corroborate coarse, and a diagonal outside 3-120 inches means the
density is unknown rather than wrong.
"""

from __future__ import annotations

import glob
import math
import os
from dataclasses import dataclass, field

from . import log

_CONNECTOR_GLOB = "/sys/class/drm/card*-*/"
_EDID_HEADER = b"\x00\xff\xff\xff\xff\xff\xff\x00"


@dataclass
class EdidInfo:
    connector: str = ""        # kernel connector name, e.g. "DP-2"
    manufacturer: str = ""     # 3-letter PNP id, e.g. "ACR"
    product_code: str = ""     # 4 hex digits, e.g. "0DF0"
    serial: str = ""           # descriptor 0xFF, else 32-bit serial, else ""
    model: str = ""            # descriptor 0xFC, may be ""
    width_mm: float = 0.0      # panel orientation; see match_orientation()
    height_mm: float = 0.0
    raw_length: int = 0

    @property
    def hardware_id(self) -> str:
        """Same shape as the Windows HardwareId: PNP id + product code."""
        return f"{self.manufacturer}{self.product_code}" if self.manufacturer else ""

    @property
    def stable_key(self) -> str:
        """Identity that survives reboots, dock cycles and reshuffles.
        The connector name is only a last resort: it follows the port, not
        the panel."""
        if self.serial:
            return f"{self.hardware_id}#{self.serial}"
        return f"{self.hardware_id}#{self.connector}"

    @property
    def diagonal_inches(self) -> float:
        if self.width_mm <= 1:
            return 0.0
        return math.hypot(self.width_mm, self.height_mm) / 25.4


def _read_file(path: str) -> bytes:
    try:
        with open(path, "rb") as fh:
            return fh.read()
    except OSError as ex:
        log.debug(f"Could not read {path}: {ex}")
        return b""


def _is_connected(connector_dir: str) -> bool:
    try:
        with open(os.path.join(connector_dir, "status"), "r", encoding="ascii") as fh:
            return fh.read().strip() == "connected"
    except OSError:
        # No status file: fall back to "a non-empty EDID means connected".
        return True


def enumerate_edids() -> dict[str, EdidInfo]:
    """One EdidInfo per connected connector with a readable EDID."""
    result: dict[str, EdidInfo] = {}
    for connector_dir in sorted(glob.glob(_CONNECTOR_GLOB)):
        connector = os.path.basename(connector_dir.rstrip("/"))
        # "card1-DP-2" -> "DP-2"; the kscreen output name matches this.
        name = connector.split("-", 1)[1] if "-" in connector else connector
        if name.startswith("Writeback"):
            continue
        if not _is_connected(connector_dir):
            continue
        blob = _read_file(os.path.join(connector_dir, "edid"))
        if len(blob) < 128:
            continue  # disconnected or unreadable: nothing honest to report
        info = parse_edid(blob, name)
        if info is not None:
            result[name] = info
    return result


def parse_edid(edid: bytes, connector: str = "") -> EdidInfo | None:
    if len(edid) < 128:
        return None

    info = EdidInfo(connector=connector, raw_length=len(edid))

    if not edid.startswith(_EDID_HEADER):
        # Corrupt headers exist in the wild; the rest of the block is usually
        # still fine, so warn and carry on rather than dropping the panel.
        log.debug(f"{connector}: EDID header is not the standard magic; parsing anyway.")

    info.manufacturer = _decode_manufacturer(edid[8], edid[9])
    info.product_code = f"{edid[10] | (edid[11] << 8):04X}"

    # Coarse but dependable: the basic block always carries centimetres.
    coarse_w = edid[21] * 10.0
    coarse_h = edid[22] * 10.0

    # The first descriptor is only a detailed timing descriptor when its
    # pixel clock is non-zero; otherwise it is a monitor descriptor and
    # bytes 66-68 are not dimensions at all. The Steam Deck's internal
    # panel is one of the displays that gets this wrong if unchecked.
    fine_w = fine_h = 0.0
    if (edid[54] | (edid[55] << 8)) != 0:
        fine_w = edid[66] | ((edid[68] & 0xF0) << 4)
        fine_h = edid[67] | ((edid[68] & 0x0F) << 8)

    # Trust the millimetre values only when they corroborate the coarse
    # ones. Disagreement means we misread the descriptor.
    fine_is_plausible = (
        fine_w > 0
        and fine_h > 0
        and (coarse_w <= 0 or abs(fine_w - coarse_w) <= max(10.0, coarse_w * 0.15))
        and (coarse_h <= 0 or abs(fine_h - coarse_h) <= max(10.0, coarse_h * 0.15))
    )

    if fine_is_plausible:
        info.width_mm, info.height_mm = float(fine_w), float(fine_h)
    elif coarse_w > 0 and coarse_h > 0:
        info.width_mm, info.height_mm = coarse_w, coarse_h

    # A panel reporting a diagonal outside this range is reporting nonsense.
    # Zeroing the dimensions makes the engine fall back to ratio 1.0, which
    # is the only honest answer when the density is unknown.
    diagonal = info.diagonal_inches
    if info.width_mm > 0 and (diagonal < 3.0 or diagonal > 120.0):
        log.warn(
            f"Implausible EDID dimensions for {info.model or connector} "
            f"({info.width_mm:.0f}x{info.height_mm:.0f} mm, {diagonal:.1f}\"); "
            "density will be treated as unknown."
        )
        info.width_mm = info.height_mm = 0.0

    info.serial = _read_serial(edid)
    info.model = _read_descriptor_string(edid, 0xFC)
    return info


def match_orientation(width_mm: float, height_mm: float,
                      pixel_w: int, pixel_h: int) -> tuple[float, float]:
    """A panel reports its dimensions in the panel's own orientation, while
    the desktop mode may be rotated. Match them up or the density comes out
    transposed. (Ported from the tail of Displays.cs.ApplyEdid.)"""
    if width_mm > 0 and pixel_w > 0 and pixel_h > 0:
        desktop_is_landscape = pixel_w >= pixel_h
        panel_is_landscape = width_mm >= height_mm
        if desktop_is_landscape != panel_is_landscape:
            return height_mm, width_mm
    return width_mm, height_mm


def _decode_manufacturer(b8: int, b9: int) -> str:
    packed = (b8 << 8) | b9
    chars = [((packed >> shift) & 0x1F) + 0x40 for shift in (10, 5, 0)]
    if not all(0x41 <= c <= 0x5A for c in chars):
        return ""
    return "".join(chr(c) for c in chars)


def _read_descriptor_string(edid: bytes, tag: int) -> str:
    """Descriptor strings (0xFF serial, 0xFC model name) live in the four
    18-byte descriptor slots, printable ASCII terminated by 0x0A."""
    for off in range(54, 54 + 4 * 18, 18):
        if off + 18 > 128:
            break
        if edid[off] != 0 or edid[off + 1] != 0 or edid[off + 2] != 0:
            continue
        if edid[off + 3] != tag:
            continue
        chars = []
        for i in range(5, 18):
            b = edid[off + i]
            if b in (0x0A, 0x00):
                break
            if 0x20 <= b < 0x7F:
                chars.append(chr(b))
        return "".join(chars).strip()
    return ""


def _read_serial(edid: bytes) -> str:
    serial = _read_descriptor_string(edid, 0xFF)
    if serial:
        return serial
    # Fall back to the 32-bit serial in the basic block.
    value = edid[12] | (edid[13] << 8) | (edid[14] << 16) | (edid[15] << 24)
    return f"{value:08X}" if value else ""
