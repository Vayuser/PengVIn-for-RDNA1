# Spotify Radio

Keeps Spotify audio routed through the title's radio. With Spotify selected and the radio wheel open, `J` or gamepad Square skips to the previous track and `L` or gamepad Circle skips to the next track.

## Compatibility and limits

- **Custom station coexistence:** Spotify Radio can register before or after another mod that appends a custom radio station. Its wheel cell is matched by the private station identity (`STATION_KEY`) and the live station order among unlocked stations, not by whichever blank icon cell appears first. If the registry identity, order, carousel count, or blank-cell match is ambiguous or unverified, Spotify Radio fails closed for icon painting and shared label/track metadata instead of overwriting another station's fields.
- **Post-append behavior:** If another custom station is appended after Spotify Radio, the mod continues to track live published total/unlocked counts and its station slot remains valid. Its carousel position follows the updated live order, and selection/other-station bounds use the live published slot range with `255` treated explicitly as the radio-off index.
- **No hot unload:** PengVIn keeps native mod libraries mapped for the process lifetime (`RTLD_NOW | RTLD_LOCAL`, no `dlclose`). Hot unloading or `dlclose` of this mod is unsupported. Enabling, disabling, or reloading Spotify Radio takes effect on the next title launch/restart.
- **Restart after disable or post-append changes:** On a clean shutdown or in-session error disable, Spotify Radio restores its own registry snapshot only when the live table and counts still match what it published. If another mod appended or modified the registry afterward, restoration is skipped without clobbering the other mod's stations. Restart the title for a clean registry state after a disable or after another custom-station mod changed the registry.
