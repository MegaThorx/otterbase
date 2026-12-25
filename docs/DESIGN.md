# Design

How Otterbase looks, and why. The app icon sets the theme: an otter in a river. Surfaces are
river water, text is the cream of its belly, and the one bright teal marks what to do next.
[ARCHITECTURE.md](ARCHITECTURE.md) says where the code goes.

## Colors

These are the dark colors, "Otter river", the default when the app is dark. By day it is "Otter
shore", where the same roles follow from a few colors in `features/appearance/themes.rs`. The other
schemes stay, and everything below must work with all of them. So code never names a color itself; it
asks the theme for a role.

| Role | Color | For |
| --- | --- | --- |
| River bed | `#0c222a` | Fields, code blocks, the track of switches between a few choices |
| Deep | `#102b34` | The window: title bar, sidebar, bars, heads of tables, notes, cards |
| Water | `#173842` | The sheet where the user works, drawers, dialogs |
| Shallow | `#214852` | Buttons, menus, and rows under the mouse |
| Ripple | `#2c6873` | What is under the mouse in a menu, and buttons under it |
| Line | `#2d5a65` | Borders of fields, separators; lines between rows are `#1f4650` |
| Current | `#1f5a62` | What is chosen |
| Surface | `#58d0c8`, with `#04252a` on it | The main action, focus, what is switched on |
| Cream | `#f6ecdd` | Text |
| Mist | `#a9c0c1` | Quiet text |
| Fur | `#d9a077` | Keys, folders, and the dot of what isn't saved |
| Belly | `#f4dfc4` | Names of keys on the keyboard |
| Coral | `#ff9078`, with `#3a0d04` on it | Production, errors, what can't be undone |
| Amber | `#f0bd57`, with `#332200` on it | Staging, warnings |
| Kelp | `#8fd19a` | Done, added |
| Sky | `#9ccbf5` | Notes, functions |

Cells: changed `#5a4425`, new `#1f5647`, to be deleted `#6b352c` with the text struck out.
SQL: keywords `#74dbd3`, text `#eebc91`, numbers `#f3d083`, functions sky, tables `#d5b8f2`,
comments `#8fb0b0`.

A color never says something alone. There is always a word or an icon with it. Text has a
contrast of at least 4.5 to 1.

## Letters

Nunito for titles, tabs, buttons, and heads of columns, in bold. Nunito Sans for everything
that is read, at 13 px, with figures of one width. JetBrains Mono for SQL and types.

## Shapes and sizes

Steps of 4 px. Rows of tables are 30 px high, entries of the tree 28, bars 48, fields and
buttons 32, buttons with only an icon 30. Areas are 8 px apart, without lines between them.

Buttons are round at the ends, like pebbles. Fields have a radius of 10, menus 14, the sheet 16,
dialogs and drawers 20, tags are round. Only what floats (menus, dialogs, drawers, notices) has
a shadow.

Icons are lines of 1.5 px with round ends, in a box of 16 px. Teal ones hold rows, sky ones are
code, fur ones are keys and folders.

## The window

- One title bar of 48 px that the app draws itself: the otter with the main menu, the connection
  with its environment, the field that goes to objects and commands, and the window's buttons.
  Nothing else.
- The sidebar lies on the window, without a frame of its own. It switches between objects and
  saved queries.
- Tabs lie on the window too. The active one is part of the sheet below it.
- Below the sheet, the panels: History, Terminal, Transfers. Others, such as usages, only appear
  there once they were asked for.
- At the bottom the waterline, 38 px high, with two waves, and the state of the connection in it.
  Teal as a rule, amber (`#7d5a14` and `#60430b`) on staging, coral (`#8e3423` and `#6f2517`) on
  production, where the word stands in it as well. The waves only move while something runs, and
  not if the system asks for less motion. A window at rest draws nothing.

## Menus and bars

The app has a lot of commands. The user should only see those that make sense where they are.

- Not possible here? Not shown. Gray entries only stay where one would look for them, such as
  saving when nothing was changed.
- A menu with more than ten entries puts those that belong together into lists. The name of a list
  says what is in it: "New", "Maintenance", never "More" or "Other", and never what one of its
  entries is called. No list has lists of its own, and none has a single entry.
- An entry says what it is about if the menu doesn't: "Edit connection…", not "Edit…".
- Where things of one kind are listed, a "+" makes another.
- A bar shows two or three actions with words, and "…" for the rest.
- Everything can be found with Ctrl+P, and there with its shortcut. What works right now comes
  first.
- The main menu only has what always works: new query, open file, scheduled jobs, settings, help
  and shortcuts, quit.
- While a statement runs, "Stop" takes the place of "Run". "Commit" and "Roll back" are only there
  in an open transaction.

## Edges

An edge that can be dragged has a small grip in its middle at all times. Under the mouse, all of it
lights up. `ui::h_resizable` and `ui::v_resizable` bring both.

## Forms

- Short questions are dialogs. Whatever has more than a handful of fields, such as importing or
  a connection, is a drawer from the right, so that what it is about stays in view.
- Buttons are at the bottom right, the main one last. It says what happens: "Import", not "OK".
- One main button at a time. What can't be undone is coral.

## The otter

It appears where there is nothing to work with, and never covers data: it floats on the start
page, looks out of the water when a result is still to come, dives when nothing was found, holds
paws with another one while connecting, and sleeps when all is quiet. It can be turned off.
