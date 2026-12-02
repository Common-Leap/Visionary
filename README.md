# Visionary

Visionary is a desktop editor for the fighters of Super Smash Bros. Ultimate: their moves, hitboxes, hurtboxes, effects, sounds, gimmicks, parameters and roster entries. Models and animations are previewed but edited in other tools. With the included Skyline plugin, most edits show in the running game as you make them.

## Download

Each [release](https://github.com/Common-Leap/Visionary/releases) has a Linux `.tar.gz` and a Windows `.zip`. Both hold the editor, the in-game plugin `plugin/lib_effect_viewer.nro` and a `plugin-source/` folder. Keep `plugin-source/` next to the editor: Export mod builds each mod's own plugin from it.

On Windows, install the Microsoft Visual C++ Redistributable if the editor does not start. On Linux, `scripts/install_linux_desktop.sh` adds a launcher and icon to your desktop.

## Game data

Dump the `fighter` and `effect` folders from the game's `data.arc` with ArcExplorer, and keep them under one export folder:

```text
ArcExplorer export/
├── fighter/
├── effect/
├── ui/        (optional, for the roster and the character select screen)
├── stage/     (optional, stages to preview moves on)
└── item/      (optional, items fighters hold in their moves)
```

Choose that folder with Choose game dump in the left panel or in File > Sources. Visionary never changes a file in it. A folder without `fighter/` or `effect/`, or one that looks like a mod, still opens; File > Sources says what it lacks.

## Connecting to the game

Visionary's live preview runs on the [Eden](https://eden-emu.dev/downloads/) emulator's Nightly channel. Eden Nightly changes often, so update it before troubleshooting a connection.

1. In Eden, open Configure > System > Network and set Network Interface to the network card the computer uses (Ethernet or Wi-Fi). The plugin cannot be reached while it is unset.
2. Put `lib_effect_viewer.nro` in Skyline's plugins folder. It needs the Skyline runtime plugins. Keep only one copy of it installed, and replace it with the one from each release.
3. Start the game, then Visionary. The editor connects on port 7878 by itself when both run on the same computer.

Visionary finds the SD card of Eden, yuzu, Ryujinx, sudachi, suyu, citron and torzu in their usual places. When it finds more than one, it uses the one the game wrote to last. For a portable or custom install, set `VISIONARY_SD_DIR` to the emulator's SD root before starting Visionary. `VISIONARY_CACHE_DIR` moves Visionary's cache and temporary files.

An exported mod carries its own `plugin.nro`, so it works without the editor.

## Projects

On launch, once a game dump is set, Visionary offers to resume the last project, start a new one, open one (`modproject.json`), import a mod as a project, or look around without a project. The same choices are in the File menu. A project holds every edit and saves itself about a second after each change; File > Save as moves it to a new folder.

File > Sources lists every input in load order and what is missing from each:

1. The base game: your ArcExplorer dump, the same for every project.
2. Reference mods: the enabled entries of the Mod Library.
3. This project's files: the project's `romfs/` folder.
4. Moveset code: the Rust crate linked to the project.

A file in the project's `romfs/` wins over everything else, in the fighter list and in previews, so an edited copy of a model previews instead of the game's. The dump decides a fighter's model, motion and parameter paths, and mods add fighters and costume slots. The dump and the Mod Library belong to the computer. The project's files and its moveset link belong to the project and are saved in `modproject.json`.

With a project open, the fighter list has two groups: In this project, and Everything else (collapsed). A fighter is in the project when you added it, when it has files in the project's `romfs/fighter/<name>/`, scripts in the linked crate, or saved edits. Editing a fighter adds it. Right-click a fighter to add it to the project or remove it; the menu says why a fighter with edits stays listed.

A mod that plays its own character on a vanilla fighter's extra slots, like Shy Guy on Pac-Man's c40 to c47, is listed under its own name. Hover it to see the base fighter and slots. Right-click a fighter and choose Forget fighter to hide it and drop its cached scripts, saved edits and live previews; the dump and mod files stay. Restore beside the Fighters heading brings forgotten fighters back.

## Editing a move

Pick a fighter and a move on the left. The tabs beside the viewport hold the move's commands:

- Hitboxes: the move's frame data, then attacks, grabs, wind, detection boxes, throw damage and changes to hitboxes already out.
- Hurtboxes: which hurtboxes are invincible or intangible and when, and armor for the whole fighter.
- Motion & state: facing, speed, kinetics, animation rate, ground and air, and stored values.
- Sound & feedback: move sounds, camera shake, controller rumble and expression animations.
- Visual effects: particles, trails, colour flashes on the fighter or the screen, and effect commands.

Edits preview at once. Undo and Redo work per move and survive switching moves. Restore move drops the move's edits and reloads it.

The frame data line updates as you edit. Hover a number to see where it came from.

- Startup is the first game frame a damaging hitbox is out.
- Active lists every window one is out, inclusive (`5-7, 9-10`).
- FAF, the first actionable frame, is the motion list's `cancel_frame`, or the frame after the animation ends when it sets none.
- Landing lag, for aerials, is `landing_attack_air_frame_*`. A value your linked source sets (a `param_config` override in `params.rs`) wins over the `.prc` files, and a mod's `fighter_param.prc` wins over the game's.
- Shieldstun and advantage use `floor(damage × 0.8 × multiplier + 2)` for the strongest hitbox on the startup frame, with the smash attack or aerial multiplier from `common.prc`. Grounded advantage assumes the hit lands on the first active frame; aerial advantage assumes the fighter lands right after the hit (shieldstun minus landing lag).

All figures are game frames, with `FT_MOTION_RATE` applied. Game frames start at 1, as in the scripts.

The timeline under the viewport shows every category. The Show buttons hide a category on the timeline, and hitboxes, hurtboxes and effects in the viewport too. They are remembered. Click a row or its bar to select it and jump to its first frame; click empty space to scrub.

Section names are plain words first, with the script macro where it matters. Hover a section name for what it controls.

### Hitboxes, grabs and detection boxes

A hitbox keeps the macro it was written as. `ATTACK` and `ATTACK_IGNORE_THROW` take the same arguments, but the second still hits a fighter who is being thrown, so the Macro dropdown says which one it is and the export and live preview use it. Common values come first; hit behavior, valid targets, hit feedback and the rest are in collapsible sections. A selected hitbox gets a bright outline in its own family colour.

Grab boxes are the `CATCH` calls and can be retuned like any collision. Their status kind and situation mask are kept as written.

`ATTACK_ABS` sets the damage and knockback for an opponent who is already caught. It has no bone, size or position, so it draws on the timeline only, and Applies to shows the outcome it describes: a catch, a throw, or a fighter-specific kind such as Terry's final smash. Two of them often share one id and differ only in that, so they are matched by kind.

Changes to hitboxes already out are their own rows: `ATK_POWER` sets a box's damage again and `ATK_SET_SHIELD_SETOFF_MUL` scales its shield push. Each names a hitbox id and runs on its own frame, which can be well after the box came out. A row gets an amber marker when its id never opens in the move. `ATK_HIT_ABS` and `ATK_LERP_RATIO` name no hitbox and are kept as written.

Detection boxes (`SEARCH`) hit nothing; they report what is inside them to the fighter's status code. They draw in amber. You can edit what a box looks for and which hurtbox states count. Those use the `HIT_STATUS_MASK_*` constants, a different set from the hurtbox `HIT_STATUS_*` states that overlaps them in number (`HIT_STATUS_MASK_NORMAL` and `HIT_STATUS_INVINCIBLE` are both 1). Nothing in a script ends a detection box, so it runs to the end of the move. Four of the seven vanilla `SEARCH` calls leave out the three capsule endpoint arguments; adding a capsule to one of those is written by an export, not into your source. `SET_SEARCH_SIZE_EXIST` is not edited.

Wind areas (`AREA_WIND_2ND`) come in four commands that share only their first eight arguments, so each is matched against calls of its own command. The lifetime of the radial one is an argument and moves its timeline bar. The shorter commands run until an `AreaModule::erase_wind`, which is a separate line.

### Hurtboxes and armor

Show hurtboxes on the model draws the fighter's capsules from its parameters, off by default: NORMAL light gray, INVINCIBLE cyan, XLU / INTANGIBLE amber, OFF hidden. Armor draws as an outline over them: super armor violet, reaction-value armor blue, damage-based armor orange, damage-count armor pink, an unknown mode magenta. A fighter or mod without readable parameters has no capsules; the checkbox's hover text names any entries it skipped.

Click a hurtbox on the model or in the list, pick its state and the frames, and Apply. Visionary writes a `HIT_NO` at the start and puts the capsule's own default back on the frame after. Applying again to the same hurtbox replaces the frames set before. Armor for the whole fighter works the same way with Apply armor, and the normal reaction comes back by itself the frame after.

The hurtbox lines in the script are listed below for direct editing. `HIT_NODE` and `HIT_NO` set one bone or one numbered hurtbox group, and `WHOLE_HIT` sets every bone at once. A state is shown as the span from the call that sets it to the call that restores it; `HIT_RESET_ALL` ends all of them. A `WHOLE_HIT` span is tracked apart from per-bone ones; in game it covers those bones too. `COL_PRI` also appears here. It ranks the fighter's colour blend against others, belongs with the `FLASH` commands, and ends at `COL_NORMAL`.

### Motion and state

These commands have their own timeline lanes. Values change in place and keep their frame; `REVERSE_LR`, `SET_AIR` and `KineticModule::clear_speed_all` are placed, moved or removed.

- `REVERSE_LR` turns the fighter around.
- `SET_SPEED`, `SET_SPEED_EX` and `ADD_SPEED_NO_LIMIT` set or add an x/y velocity; `SET_SPEED_EX` picks a kinetic reserve.
- `CORRECT` sets the ground correction kind, keeping named constants.
- `FT_CATCH_STOP` and `FT_START_ADJUST_MOTION_FRAME_arg1` edit their numbers.
- `CLR_SPEED` edits its kinetic reserve.
- `SET_AIR` switches the fighter to air kinetics.
- `KineticModule::change_kinetic`, `suspend_energy`, `resume_energy`, `enable_energy`, `unable_energy`, `add_speed` (x/y, z stays 0), `clear_speed_all` and `set_consider_ground_friction`.
- `MotionModule::set_rate`, `set_rate_partial`, `set_frame_partial` and `set_helper_calculation`. When a `set_frame_partial` call leaves out its `sync` argument, the game uses `true`.
- `WorkModule::on_flag`, `off_flag`, `enable_transition_term`, `unable_transition_term`, `enable_transition_term_group`, `unable_transition_term_group_ex`, `inc_int`, `set_int` and `set_float`.

Work flags are named on/off values a fighter's scripts use to signal each other, such as allowing a combo or marking a phase of a move. Their names say what they do.

Named constants are kept in exports and source edits. A live change needs a number captured from the game for the original call, so a call written only with a constant changes in the export and in your source, not live. Movement is not simulated in the editor's viewport; see it in game.

### Sound and feedback

Move sounds have a band at the bottom of the timeline, one tick per call at the frame it plays; `STOP_SE` ticks are a colder colour. ACMD says when a sound starts and never when it ends, so sounds are ticks, not bars. You can rename a sound, move a call to another frame, remove it, or add one. A name the fighter's sound bank lacks plays nothing, in game as well. A call inside a loop or a runtime branch can be removed but not moved. `SET_PLAY_INHIVIT`'s window is shown, not edited.

`RUMBLE_HIT`, `QUAKE`, `FT_ATTACK_ABS_CAMERA_QUAKE` and `ControlModule::set_rumble` can be added, moved, removed and edited in one row each. A zero duration captured from the game is passed through as written; it does not turn rumble off.

### Visual effects

The list holds the move's effect calls; All frames lists every call instead of the current frame's. Select a call to edit it. Change look opens the effect on the Effects page, and the trash button deletes the call. Restore removed brings back calls the script had. Add effect and Add colour flash add new ones.

A call's Kind is its spawn command. Switching between the follow, flip, alpha, colour, attribute, contact, random and no-stop families keeps the transform, adds or drops the second flip graphic, and fills the new command's own arguments with safe defaults.

Scale is one size, or with Per axis, a separate X, Y and Z (`LAST_EFFECT_SET_SCALE_W`, which the game uses in place of the spawn's scale). The axes are the effect's own, turned with its rotation and bone. Flat particles that face the camera stretch along their own width and height, which turn as they spin, and do not change with Z.

Add setting adds an effect rate (`LAST_EFFECT_SET_RATE`), a colour (`LAST_EFFECT_SET_COLOR`) or an opacity (`LAST_EFFECT_SET_ALPHA`). These macros change whatever spawned last, so each belongs to the spawn above it and moves with it. Colours are not limited to 1, because the game's scripts use brighter than white. Advanced overrides shows camera offset, WorkModule values, particle colour and Disabled.

An effect that ends early shows the two End flags its `EFFECT_OFF_KIND` was written with; the game's scripts do not agree on them, so each call keeps its own. Calls of the game's `null` graphic stay listed as No effect (null placeholder).

`FLASH`, `COL_NORMAL` and the `BURN_COLOR` family tint the fighter's model or the screen. They have no graphic or position, so they show a colour picker instead. They usually come in pairs: one call snaps to a colour and a `_FRAME` call fades it. `COL_NORMAL`, `BURN_COLOR_NORMAL` and `START_INFO_FLASH_EYE` take no arguments; where they sit decides how long the tint lasts.

A spawn written inside a condition keeps it, so a graphic that faces one way per side or a recolour per costume still does one thing at a time. Lines the editor has no field for stay beside the call they followed and show under Kept as written.

## Viewport

The camera turns about whatever is centred, so something you pan to stays centred while you orbit. Settings offers three mouse schemes:

- SSBH Studio (default): left drag orbits, right or middle drag pans, scroll zooms.
- Visionary: left drag pans, right or middle drag turns.
- Blender: middle drag orbits, Shift + middle pans, Ctrl + middle zooms. Alt + left drag as middle drag helps on trackpads.

Double-click returns to the default angle. With the pointer over the viewport, numpad 1, 3 and 7 look from the front, right and top (with Ctrl, the opposite side), numpad 9 turns to the opposite view, Home frames the fighter, Period frames the selected hitbox, and the arrow keys pan. Click an axis of the direction widget to look along it, click again for the other side, or drag it to orbit. A red X line and a blue Z line on the ground mark the world axes.

The gear in the viewport's corner opens Settings, saved to `preferences.json` in your config folder (`%APPDATA%\visionary\` on Windows):

- Show console window (Windows), Interface scale (also Ctrl + and Ctrl -), Background, Floor grid, World axes and Bloom.
- Helper bones applies the model's `model.nuhlpb` as the game does, so helper bones move the mesh and anything placed on them.
- Camera position, angle, field of view, near and far clipping, Reset view, Save as default and Reset default.
- Camera animation plays a `.nuanmb` camera (a Final Smash or stage camera from the fighter's `camera/` folder) along the timeline.

The reset button beside the gear returns the camera to its default view.

Scale appears in the toolbar when the fighter isn't drawn at 1.0. The fighter starts at its `fighter_param` scale or your moveset's `param_config` override. A linked moveset's frame callback wins over that: `ModelModule::set_scale` resizes the model, `AttackModule::set_attack_scale` the hitboxes and `GrabModule::set_size_mul` the grab boxes, each read on its own. Hover the label for each value and the line it came from.

Thrown fighter picks the opponent held in grabs and throws, and its costume. On throws it plays that costume's thrown animation, matched to the throw's direction or to the thrower's own set (`shizue_special_s_thrown_f`). The game also picks `_dx`, `_big` or `_girl` variants by thrower; choose those from the list.

Each costume loads the way ARCropolis loads it: the folder's own file, then a `config.json` share (`share-to-vanilla` or `share-to-added`), then the game's file. Model and Motion notes appear when a costume borrows files; hover them to see each file's source. The viewport follows motion list animation references across a fighter's motion folders, including Kirby's copy abilities.

The stage picker shows a move on a stage from the dumped `stage/` folder, aerials above it and ledge moves on its ledge.

## Making moves and gimmicks with nodes

The node editor is not finished. Some blocks don't update live yet, many fighter mechanics aren't supported as gimmicks, and most fighters have barely been tested.

Open Move nodes to make a move, or Gimmicks to work on a whole character.

1. Pick the fighter and the move slot to replace, such as Mario's `special_n`.
2. Under Start a new move, pick a starter such as Quick strike or Shoot a projectile, or Empty move. Undo brings back what was there.
3. Click a block to change it; the panel explains it. Blocks from the list on the left go after the selected one.

Blocks run left to right under a frame ruler. With nothing selected, What this move does reads the move back in sentences; click a line to find its block. An If block has three outputs: Yes and No for each answer, and After, which runs either way.

With the game connected, each finished edit reaches the match by itself. Updates live at the top confirms it, or names a block that can't go live yet.

The Gimmick part of the block list adds rules that run all the time, such as when the fighter deals or takes damage, timers and meters, plus ready-made gimmicks like extra jumps. Tell a gimmick lets a move talk to one. The Gimmicks tab also edits a fighter's own parameters. Custom characters keep their donor's controls, and costumes of one donor share its gimmick state.

## Effects page

The Effects page (Ctrl+Shift+E) changes how the fighter's effects look.

The list on the left holds every effect in the open file. Hover one to see the moves that spawn it; effects no move spawns are greyed. Search finds effects by name or move. The switch over the view plays the selected effect Alone, looping with the fighter hidden, or In a move that spawns it.

Look edits one part's brightness, size, colours, texture and every other setting; Parts and timing sets when each part starts and how long it runs. Colours take a picker, a code like `#FF8800`, or numbers, which can go above 1 as the game's do.

Some settings are built into a part's shader: billboard type, Stretch with speed, how many colour, opacity and size keys it has, the colour and opacity processes, texture inputs and blends, soft particles, decals, fresnel and distance fades, alpha test, refraction, distortion and the custom shaders. Changing one builds the part a new shader for its settings, in the preview, a live send and an export. When a part has to keep its own shader, the status line says which part and why.

Every edit shows in the view as you make it. Send effect edits now hands them to the running game; play the move again there to see them. File > Export effect file writes the edited `.eff`. Tools > Borrow effects copies an effect from another fighter.

Live effect previews ride on a carrier built from the game's effect files. When the folder you opened is a mod rather than a full dump, the carrier and each borrowed file are looked up in both. If the carrier can't be built, the send stops at once and names the missing file.

## Roster

The Project page's Across the game tiles open the Roster window at Select screen, Fighter values or Installed mods, and New character opens it at that tab.

Installed mods imports compiled mods: folders, or `.zip` and `.7z` archives, several at once. Visionary finds the game folders inside whatever a mod ships with and says which level it used. Each mod can be turned on or off, renamed and moved in load order. Later mods win a file an earlier one also has, and every conflict is listed per fighter with the winner. Mods with a compiled `.nro` plugin are marked, because Visionary can't read compiled code: for those fighters the editor shows the game's script, not the mod's. Archives are unpacked into Visionary's cache; folders are used in place.

Select screen needs the dumped `ui/` folder. It shows the roster in the game's order, from `disp_order` in `ui/param/database/ui_chara_db.prc`, with modded and project characters marked. Drag a portrait to move it, or hide a character and bring it back later. Visionary looks for the roster file in the dump first, then in each enabled mod in load order. Changes are stored as differences, so an export rebuilds the roster from whatever base file is installed. The number of columns is a display choice; the order is what matters.

New character adds a character as a costume of an existing fighter: pick who it plays as, its name, its skins and a folder for its files. It gets its own model, animations, effects, name and moves, and you pick it by choosing that fighter and then its costume. It has no square of its own on the select screen. The window reports what is still missing, including animation files no motion list names.

Fighter values edits weight, gravity, speeds, jump heights, landing lag, shield size and the rest from `fighter/common/param/fighter_param.prc`, grouped and explained, with the game's value beside anything you change. These are per fighter, not per costume, so a costume character shares them with its donor.

Roster and value changes are read when the select screen or a fighter loads, so they show after backing out to the select screen.

## Your own source code

By default Visionary reads ACMD scripts from an online archive of the game's scripts. If you have modded a move, link your plugin's Rust project in File > Your source code (the folder with its `Cargo.toml`). The link is saved with the project.

Each category is resolved on its own: your `game_attackairn` gives the hitboxes, and the move's effects and sounds still come from the game's scripts unless your project defines them. The status line says where the open move's script came from: your source, the game, the project's saved copy or a live capture.

### How your project is read

- `cargo metadata` decides which crates the workspace builds and where their plugins go.
- Only compiled code counts: files are followed through each crate's `mod` tree, so a `srcOLD/` backup or a copied dump beside the crate is ignored.
- Both the smashline layout (`Agent::new("mario")`) and the older `#[acmd_script(agent = "…", script = "…")]` attributes are read. `pacman::install(pacman)` after `let pacman = &mut Agent::new("pacman")` gives that whole module to `pacman`.
- `.acmd`, `.game_acmd`, `.effect_acmd`, `.sound_acmd`, `.expression_acmd` and `install_acmd_script!` are read under the script name they register. When an agent registers a script twice, the later one wins, as in game. A `game_` function that is never registered is ignored, and status functions are never taken for ACMD.
- `ATTACK(agent, …)` from `use smash_script::macros::*;` reads like `macros::ATTACK`, and the agent can have any name.
- One-line blocks such as `if is_excute(agent) { ATTACK(…); }` read like the multi-line form.
- A script that only calls a shared function shows that function with the caller's arguments filled in where they are certain. Values that aren't certain are named on the status line, and saving is refused, since the body belongs to every caller.
- Custom motions named in `motion_list.bin` only by hash are named from ParamLabels, your source, compiled plugins, `motion_list.yml` and the animation file names.
- Single-arm `macro_rules!` that build a `Hash40` from strings, such as `cmn!("swing_06")` or `se!("jump01")`, show the name they hash.
- `const` values show where they are used: float constants always, integer constants when cast (`LIFTOFF_FRAME as f32`) or named like a quantity.
- A function whose body is one macro call built from its own parameters reads as that call. A name defined twice with different values is left alone.

### Editing your source

In File > Your source code, pick Hitboxes or Effects to open the move's function in a text editor. Typing updates the timeline, viewport and live game when the text settles; half-finished code is ignored and the last readable version stays. Dragging a value in the panels writes it back into the text. Nothing is saved until you press Save, which rewrites only that function. Revert puts the script back as loaded.

When one fighter and script name is defined by more than one function, Visionary lists the files instead of guessing; remove the duplicate and press Rescan. When the duplicates are in separate crates, link the crate you build.

Edits keep your style. A value changes in place. A hash written through your macro stays in it (`se!("jump01")` becomes `se!("jump02")`). A value written as a constant changes the constant's definition, and the report says how many other places use it. A value a helper fixes inside its body is refused with a note. Added lines use the file's own macro path, agent name, frame style, indentation and line endings.

Values are written into your source; structure is not. Adding, removing or moving a call, renaming a graphic, switching a macro or command, and anything inside a branch, a loop or an ambiguous layout is applied by an export and listed in the report instead. Effect timing is moved in your source when the call sits in its own flat frame block, along with its paired stop. Write edits into your source applies a move's edits to the file directly. When you leave a move with edits not yet written, Visionary offers to write them.

A category your project lacks (a hitbox mod usually has only `game_`) is created the first time you edit it: the game's own text with your edit, written next to the rest of the move and registered the way your project registers scripts. If Visionary can't tell how your project registers them, the function is still written and the status line says so. A move you haven't edited is never written.

### The generated code

Show switches between your source, the code an export would write for the move right now, and both. It runs the real exporter, works without a linked project, and works for a move captured live from the game, which has no script file anywhere.

Every export reads its generated code back and compares it with the move on screen, field by field. It stops if the code isn't valid Rust, if a single value would ship different from what you set (a hitbox's `0.35` written as `0.3`), or if the mod would be broken in another way, such as a quote in a graphic name or two moves whose names collapse onto one function. Calls issued twice, empty blocks and similar waste are only noted. Lines the editor has no field for are copied through in place, inside their `if`, and listed; the few that can't be kept are named in the export summary and in the exported mod's `README.md`. Timing checks are skipped for scripts with their own branches or `FT_MOTION_RATE`.

Live effect retiming uses the same frames as the editor, frame 1 included. A timing edit that arrives after its frame shows on the next playback.

### Building and deploying your plugin

Build & Deploy in the link header runs `cargo skyline build --release` on your crate and copies the plugin where you chose. It needs the `cargo-skyline` toolchain.

The first time, and whenever it finds a new place, it lists what it found on the emulator's SD card and asks which get the plugin:

- copies with the same file name under `ultimate/mods/`, the Skyline plugins folder, or the emulator's `load/` folder;
- a mod that ships the plugin renamed to `plugin.nro`, recognised by your crate's source paths compiled into it. This is a guess, so it starts unticked;
- smashline's `development.nro`, when your plugin exports `smashline_install`. Press L + R + D-pad Up in the game's menus to reload it.

Nothing is replaced without your yes, and the answers are kept per project. Deploy to lists the chosen places and adds a mod folder Build & Deploy can't find. The build reports on the status line, with the first compiler error when it fails. Replaced files are kept in Visionary's data folder under `moveset-build/replaced/`, and the full log in `moveset-build/<plugin name>.log`; nothing is left beside the plugin, where Skyline would load it twice.

## Motion list

Tools > Motion list edits every field of the fighter's `motion_list.yml` or `motion_list.bin`: motion kinds, scripts, up to three animations from the folder's `.nuanmb` files, flags, blend frames, cancel frames and intangibility frames. Motions can be added, duplicated, deleted and renamed. When a folder has both files, the newer one is read.

Save writes only your files. A list in the project's or the linked moveset's `romfs/` is saved in place. The game's or a mod's list is saved as a new file in the project's `romfs/` at the same game path, where Export mod picks it up. Saving a `.yml` drops its comments, and asks first. The game reads the motion list when the fighter loads.

## Models and animations

On the Project page, pick a fighter costume and add a model folder, animations or `swing.prc`. They are copied into the project's `romfs/fighter/<fighter>/`; edit those copies in your other tools. Add only the files you changed; the rest come from the costume's dumped files, which must include the full model and motion folders with `motion_list.bin`. Animation names must match the entries they replace, and a new skeleton must keep the fighter's own bones.

Start Visionary once before the game: it installs Visionary Live Assets on the emulator's SD card. Turn it on in ARCropolis and restart the game the first time. Then, with the game connected, Show in game loads your files on the fighter in the match, and Stop puts the originals back. The fighter must not hold an item while it loads, and don't call an Alucard assist trophy during a preview.

Visionary checks a model before showing it, after adding it and on export, with SSBH Editor's checks. A file that can't be read, a mesh or material that doesn't exist, a shader label the game lacks, or a cube map in a 2D slot (or the reverse) stops Show in game. Missing vertex attributes, RENORMAL meshes without `model.adjb` entries, sRGB mismatches, clamped tiling, weights that don't sum to 1, duplicate names and missing textures are warnings. Problems the game's own model for that costume already has are left out. Exports list the findings and are never blocked.

## Exporting a mod

Export mod in the top bar makes one complete ARCropolis mod folder. Copy it into `<SD root>/ultimate/mods/`. Edited effects go under `effect/`, and your moves and gimmicks are built into the mod's own `plugin.nro`, which needs Rust installed; Visionary lists what to install. File > Export source code writes the Rust project behind it.

File > Import a mod as a project opens a finished mod so its edits can be changed: roster changes, names, portraits and `fighter_param` differences become editable, and source code comes along as reference. Compiled ACMD, compiled effect and message files, and `.nro` plugins are kept for reference only. The import report accounts for every file.

## Building from source

Visionary needs Rust through rustup; `rust-toolchain.toml` picks the version (1.97.1). The in-game plugin and Build & Deploy need `cargo-skyline`. Cargo downloads everything else.

```bash
bash build.sh --release     # Linux
build.bat --release         # Windows
```

The Linux script also installs the launcher and icon; set `VISIONARY_SKIP_DESKTOP_INSTALL=1` to skip that. For development, use `cargo run`. Set `VISIONARY_DISABLE_PLUGIN_AUTO_DEPLOY=1` to stop the editor from rebuilding and copying the plugin at startup.

The in-game plugin builds with `plugins/slight_replica/scripts/build.sh` (or `build.bat`) into `plugins/slight_replica/target/aarch64-skyline-switch/release/lib_effect_viewer.nro`. See the [plugin guide](plugins/slight_replica/README.md).

`src/moveset_survey.rs` runs the source reader over a folder of moveset projects and reports, per project, the fighters and scripts found, conflicts and the most common unread lines:

```bash
VISIONARY_MOVESETS="/path/to/Movesets" cargo test --bin visionary moveset_survey -- --ignored --nocapture
```

`VISIONARY_SURVEY_ONLY=<folder name>` limits it to one project, and `VISIONARY_SURVEY_PLAN=1` also prints the Build & Deploy plan for each, without building or copying anything.

## Built with

- [`ssbh_wgpu`](https://github.com/Common-Leap/ssbh_wgpu), a fork of ScanMountGoat's with additions for effects, draws fighters, objects and stages. joobert added loading a model from several folders (costumes that share files through `config.json`) and scaling a fighter at its root.
- [`eff_wgpu`](https://github.com/Common-Leap/eff_wgpu) simulates and draws effects the way the game does.
- The [effect editor's](https://github.com/Common-Leap/effect-editor) libraries edit effects, build their shaders and run the effect preview.
- [`effect_library`](https://crates.io/crates/effect_library) reads and writes `.eff` files.
- The effect settings follow [EffectResearch](https://github.com/LilyLavender/EffectResearch).
