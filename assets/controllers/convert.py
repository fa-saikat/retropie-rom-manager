#!/usr/bin/env python3
"""Make ROM Manager's controller profiles from libretro's.

Usage: python3 convert.py <checkout of retroarch-joypad-autoconfig>

Writes `udev/` and `letters/udev/` next to this file. README.md says what
each one is for. Files libretro has removed aren't deleted.
"""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

# Printed A, B, X and Y the Xbox way, but the profile doesn't say so. The
# Microntek pad is the one ShopnoOS already has set up this way.
XBOX_LETTERS = {
    "Generic X-Box pad.cfg",
    "Generic_X-Box_pad.cfg",
    "Logitech_Gamepad_F510.cfg",
    "Microntek              USB Joystick          .cfg",
    "XboxGamepad(userspacedriver).cfg",
}
# In libretro's profile for this one, the face buttons also move the right
# stick, and L3 moves the left one.
MICRONTEK = "Microntek              USB Joystick          .cfg"
STICK_BUTTON = re.compile(r"^\s*input_[lr]_[xy]_(plus|minus)_btn")
# Mega Drive pads: A, B, C in a row under X, Y, Z.
NOT_XBOX = {"8BitDo_M30.cfg", "8BitDo_M30_BT_B.cfg", "8BitDo_M30_BT_X.cfg"}

SETTING = re.compile(r'^\s*(input_\w+)\s*=\s*"?([^"\r\n]*)"?', re.M)
MENU = re.compile(r"^\s*#?\s*input_menu_toggle", re.I)
FACE = re.compile(r"^(\s*input_)([abxy])(_(?:btn|axis)(?:_label)?\s*=)")
OTHER = {"a": "b", "b": "a", "x": "y", "y": "x"}


def has_xbox_letters(name, settings):
    """A at the bottom, B on the right, X on the left and Y at the top.
    libretro names buttons by where they are on a SNES pad."""
    if name in NOT_XBOX:
        return False
    printed = [re.split(r"[ /(]", settings.get(f"input_{k}_btn_label", ""))[0] for k in "bayx"]
    return name in XBOX_LETTERS or printed == ["A", "B", "X", "Y"]


def shortcuts(settings):
    """Select + R saves the game's state, Select + L loads it."""
    lines = []
    for action, button in [("enable_hotkey", "select"), ("save_state", "r"), ("load_state", "l")]:
        kind = next((k for k in ("btn", "axis") if settings.get(f"input_{button}_{k}")), None)
        if kind is None:
            return []  # No such button on this controller.
        lines.append(f'input_{action}_{kind} = "{settings[f"input_{button}_{kind}"]}"\n')
    return lines


def write(path, lines):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes("".join(lines).encode())


def main():
    source = Path(sys.argv[1]).resolve()
    swapped = 0
    files = sorted((source / "udev").glob("*.cfg"))
    for file in files:
        text = file.read_bytes().decode()
        settings = dict(SETTING.findall(text))
        lines = [line for line in text.splitlines(keepends=True) if not MENU.match(line)]
        if lines and not lines[-1].endswith("\n"):
            lines[-1] += "\n"
        if file.name == MICRONTEK:
            lines = [line for line in lines if not STICK_BUTTON.match(line)]
        extra = shortcuts(settings)
        write(HERE / "udev" / file.name, lines + extra)
        if has_xbox_letters(file.name, settings):
            swapped += 1
            lines = [FACE.sub(lambda m: m[1] + OTHER[m[2]] + m[3], line) for line in lines]
        write(HERE / "letters" / "udev" / file.name, lines + extra)
    (HERE / "COPYING").write_bytes((source / "COPYING").read_bytes())
    print(f"{len(files)} profiles, {swapped} with Xbox letters")


main()
