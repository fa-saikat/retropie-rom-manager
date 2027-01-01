# Controller profiles

These files tell RetroArch which button is which on each controller. Debian doesn't package them, and controllers do nothing in RetroArch without them.

They come from [libretro/retroarch-joypad-autoconfig](https://github.com/libretro/retroarch-joypad-autoconfig) at commit `054056810fc306ab307498511d0c2971cadd7420`, under the licences in `COPYING`.

## Two sets

Where a game asks for A, the button with A on it should do it. RetroArch names buttons by where they are on a SNES controller, where B is at the bottom. On an Xbox controller, A is at the bottom.

- `udev/` keeps libretro's positions. We use it for systems whose emulators go by position too, such as PlayStation, Nintendo 64 and Dreamcast, and for Mega Drive and arcade games, whose buttons don't match these letters.
- `letters/udev/` swaps A with B and X with Y on controllers with Xbox letters. We use it for every other system, so A on the controller is A in the game. Profiles for other controllers are the same in both sets.

`BY_POSITION` in `src/retroarch.rs` lists the systems that use the first set.

## What we changed

- We removed every `input_menu_toggle` line. Those lines make the Guide button open RetroArch's menu, and on ShopnoOS that button opens the hub.
- We added Select + R to save the game's state and Select + L to load it, on controllers that have those buttons.
- In the Microntek profile, we removed the lines that made buttons move the sticks too.

## Updating

Run `python3 convert.py <checkout of the libretro repository>` in this folder, then update the commit above.
