# Changelog

## Unreleased

- Fixed: programs muted by Tacet stayed muted after Tacet quit. Quitting, logging out and uninstalling now unmute them; blocked programs are muted again at the next start, and a start after a crash cleans up
- New `--release` option: unmute programs left muted by a crash without starting Tacet

## 0.2.1

- Fixed: the allow/block switch and the … button in the program list did not react to clicks
- More room throughout: larger controls, consistent text sizes and spacing on every page
- Proton games show the game executable instead of the Wine loader under their name

## 0.2.0

- Programs page redesigned: one list with icon, name, state and an allow/block switch; mute, input choice and forget moved to a menu (… button or right-click)
- Programs are named like in a task manager: desktop entry name and icon, Steam games by their store name and icon
- Programs that hold the microphone open without recording (common for games) show as "Microphone open, idle" and no longer trigger notifications
- Screen-share and other recorders of program output are no longer listed as microphone users
- Native PipeWire streams are matched to their process
- Existing history without rules is cleared once, since program keys changed

## 0.1.0

- Application window with programs, noise filter, shortcuts and settings; keeps running in the tray when closed
- List of programs recording from the microphone, with programs seen before
- Block or mute per program; blocked programs are muted as soon as they record
- Choose the input per program
- Mute all inputs from the tray, a shortcut or the command line
- Push-to-talk and push-to-mute through KDE's global shortcuts
- Noise filter (DeepFilterNet or RNNoise) through PipeWire's filter-chain, adjustable while running
- Level lock against automatic gain control
- Notifications for new and blocked programs
- In-app updates with signature check
