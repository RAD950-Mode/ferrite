# Ferrite's UI rules

Ferrite aims to be an opinionated radio that's easy to use: one good way to do each thing, the common tasks in the fewest presses. These rules keep work from different people feeling like one radio. The manual is the spec; this page is the short version for anyone changing a screen on the radio.

## Hard rules

A branch that breaks one of these isn't merged until it's fixed.

1. **A key means the same thing everywhere.** BACK backs out, hold BACK goes home, MENU is OK and hold MENU opens this screen's options, PTT transmits. No setting changes what a key does, and keys can't be reassigned.
2. **Menus never change shape.** A menu number opens the same item in every mode, on every screen. An item that doesn't apply is shown greyed, not hidden. New items go at the end of their group. From 1.0.0, existing numbers stay put until 2.0.
3. **Lists behave alike.** In every list the knob and ▲▼ move the selection, one row a step, and the list wraps at both ends. A level (volume, brightness, 1–10 and the like) stops at its ends instead.
4. **Only destructive actions confirm.** Deleting or overwriting (a channel, a zone, the inbox, a reset) asks first on the shared confirm screen (`screens/confirm.rs`), naming what goes and what's kept: OK (MENU) confirms, BACK cancels. Nothing else asks; a change takes effect as it is made.
5. **Nothing moves on its own.** The active slot, the screen and the selection change only when the user changes them. Activity shows where it is: on the slot's card, as a toast, in the inbox.
6. **The status bar stays short.** Only the clock, the screen's name, key lock, scan, the inbox count, Bluetooth and the battery, plus anything that changes what a key does right now. Everything else goes on the Status screen.
7. **A toast is one line**, shown for 3 s over the hint bar. It never covers the frequency.
8. **The screen is 240 × 320 portrait.** Status bar rows 0–19, content 20–299, hint bar 300–319. Nothing draws outside its area. No text is cut off unless it's fitted on purpose (`w::fit`); the simulator's clip check fails otherwise.
9. **Every screen has hints.** The hint bar shows the keys that work on this screen now, as keycaps (`BACK Back`), and only those.
10. **Fonts and colours come from the kit.** JetBrains Mono for text, Ferrite Mono Tight for frequency digits. Colours come from the theme's tokens, and must read in every theme.
11. **One name for one thing.** A thing has the same name on the radio, in the manual and in Ferrite Console. A new word for something that already has one is a bug.
12. **Transmit only on PTT.** The documented automatic transmissions (beacons and the like) are the only exceptions. No new default weakens a safety setting.

## Guidance

These are matters of judgement. A reviewer may ask about them.

- **Fewest presses for the common task.** Home first (channel and frequency, no menu), then this channel's settings (MENU), then the full menu (MENU 0).
- **One good way, not an option.** Pick sensible behaviour over adding a setting. A new setting needs a reason a user would give.
- **Number paths are the fast lane.** Rows show their digits, and typing ahead works.
- **Hold a key and turn the knob** for a level (squelch, volume, steps), rather than a menu trip.
- **Fit the screen.** A settings page or an editor fits without scrolling where it can; long lists (channels, the inbox, heard stations) scroll.
- **Calm screens.** Redraw only what changed. No animation for its own sake. A screen looks the same each time it opens.
- **Show the state where it applies:** on the card, the row, the value. Details go one press away, not on the main screen.
- **Looks may vary; behaviour may not.** Home layouts and themes change what you see, never what a key does.
- **Words:** English with Canadian spelling (colour, centre, licence), plain and short. No rule IDs, codes or developer terms on the radio. It's "Ferrite Console", not "the web app".

## Before you send it

- [ ] The simulator shots for the screens you touched look right, and nothing else changed (`cargo sim`).
- [ ] The UI tests pass (`just uitest`), and new screens have a journey test.
- [ ] Every string you added fits, and its characters are in the fonts (the tests check both).
- [ ] The manual chapter for the feature says what the screen does.
