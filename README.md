# Cranium 0.15 Arena Demo

This branch houses a demo app built on top of Cranium 0.15 prerelease code and Bevy 0.20.1.

[Project README](PROJECT_README.md)

[![License](https://img.shields.io/badge/license-MPL%202.0-blue.svg)](https://github.com/scrdest/Cranium/blob/master/LICENSE.md)
[![Crates.io](https://img.shields.io/crates/v/cranium.svg)](https://crates.io/crates/cranium)
[![Downloads](https://img.shields.io/crates/d/cranium.svg)](https://crates.io/crates/cranium)
[![Docs](https://docs.rs/cranium/badge.svg)](https://docs.rs/cranium/latest/cranium/)


<video src="video/CraniumArenaDemo1.mp4" controls muted loop playsinline width="720"></video>

[Watch the demo video](video/CraniumArenaDemo1.mp4)

## Rules:

* **Team Deathmatch** - Agents are assigned to two Teams, Red and Blue. Last Team standing wins.
* **Patrol Points** - The smaller, yellow dots are Patrol waypoints. Those are just a trick to prevent rounds from going stale - Agents will go to them if they have nothing more urgent to do, forcing Teams to clash.
* **Agents** - The Red/Blue squares with attached cones are Cranium AI-driven NPC gunmen of the respective Team.
* **Squads** - Each team's agents is currently one Squad. The code supports more Squads/Teams - but this is not showcased currently.
* **Cranium Action-first** - nearly everything Agents can do is a Cranium Action that needs to be picked by AI. Few things are hardcoded - e.g. an Agent won't shoot at an enemy unless the AI decides it should.
* **Combat 101** - Agents fight by shooting their guns (displayed as rays) at each other. A hit decrements the hit Agent's Health stat - nothing fancy. Guns have infinite ammo and mag capacity for simplicity. Walls block bullets.
* **Combat 201** - Agents' aim is imperfect; the deviation is by angles, so accuracy drops off with distance. Accuracy is also dynamic - standing still makes it better, moving/turning makes it worse, up to a limit.
* **Personality** - Each Agent has a semi-random Personality influencing their choices; currently just Courage.
* **Perception** - The cones are *viewcones*. The agents only see what's inside it. Walls occlude the view.
* **Memories and Beliefs** - Each Agent has Memories, which represent what they know - or think they know. This includes things they just saw, last known enemy positions, previous locations, and more.
* **Communication** - Members of one Squad can 'communicate' by shared Squad-level Memories using Cranium's Hivemind feature for Memories. This can include forwarding known enemy positions or recommending cover points.
* **No Clairvoyance Rule** - Agents NEVER EVER read the world directly when making decisions; they only use Memories (including Perceptions). 1v1 duels are therefore often a game of cat and mouse.
* **Deterministic** - The RNG seed is fixed per-round and reproducibility between replays is verified.
* **AI Tactics** - Agents will generally prefer being in cover. Squadmates can pair up for leapfrogging overwatch. Squads will nominate a Point Man, who scouts ahead; the rest of the squad prefers to stick together. 


## New branch, wot dis?

This demo is meant to showcase a real - if very simple and no-frills - game with a Cranium-powered NPC AI 
rather than an oversimplified toy example that would hide all the pain points you'd have to deal with in a 
real project.

What this demo is is something like babby's first Counter-Strike in 2D - a Team Deathmatch shooter, 
but paced to encourage a more tactical gameplay style to reward the bots playing smart, not running 
around spray-and-pray-style.


This demo follows Cranium's data-driven philosophy: the `assets` folder contains the 
bulk of what defines the AIs of this demo's NPCs as human-readable RON files. 

If you already have a demo executable on hand, you can mess with those to your heart's content without 
needing a Rust compiler, or even knowing how to write Rust code at all.


Do not expect interactivity (or fancy graphics, for that matter) - this is 
first and foremost a showcase of an AI middleware engine in action. 

Do feel free to modify this silly little demo to add yourself a human-controllable 
agent or spice up the presentation if you want, though - FOSS FTW!


### LLM disclosure:
-------------------

Speaking of AI, I want to be transparent: while the Cranium AI engine itself is majority artisanal, 
handcrafted humanslop (dating back years now), the demo game here is - very deliberately - majority 
LLM generated using DeepSeek V4.1 Flash 1214, this README aside. 

Why?

Beyond just a showcase, another purpose of this demo was to stress-test Cranium libraries against 
a real user who does not come with the intimate understanding of how Cranium is put together and/or 
was intended to be used for games baked in. 

If any features were missing, or documentation was lacking, or any other kind of friction, I wanted this 
build to surface this so that I can sand down the rough edges before the real 0.15 hits Cargo.


## Usage:

### Compile:

If you want to build the demo from source, make sure you've got the Rust toolchain installed, then run:
`cargo build -p cranium-demo-arena --release` 

(if you are doing this for the first time, I would recommend going off to make a hot drink of your choice 
while this runs - it will take a while as Bevy is a chonky engine to build from scratch)

Once this is done, you should have an executable, `arena.exe` (or your platform's equivalent) under 
`target/release`. You can use this for the following Run steps same as a prebuilt executable. 

Alternatively, you can build and run directly with `cargo run` instead of `cargo build`.

In either case, you can toggle the optional features:
- `logging` - adds... well, guess
- `telemetry` - this is LOCAL-ONLY metrics for measuring NPC AI performance (who won and how)
- `parallelism` - adds multicore support for decision-making; still deterministic; probably does not help performance at 3v3 scale (may even hurt it, due to extra threading overhead)


### Run:

To run the demo, you will need two things:

1) A prebuilt demo executable like `arena.exe` (see the `Compile` step above)
2) The `assets` folder with 3 files in it IN YOUR WORKING DIRECTORY - this is important!

If you use the `cargo run` route from the repo root, this is already handled for you.

Otherwise, you might want to copy either (or both) of those to one folder so that they are both in one place 
to reduce the odds of messing up the asset search path.

The Assets contain the actual AI logic for the NPC agents, so without it, there's not much of a game. As mentioned above, it's editable - you can play around with it as long as you don't break the syntax altogether.

If you don't have them, you can grab the files from the Cranium repo and create an `assets` folder by hand, 
though this should not be necessary unless the distributor messed up somehow.


#### Finally:

If the executable and `assets` are in the same folder: **just double-click `arena.exe`** (or equivalent) 
to launch the demo on most systems.


Optionally, you can also run it via terminal. This also lets you pass some optional arguments:

`arena.exe [seed] [round] [blue_asset_filename]`

- `seed` sets the RNG seed for the whole demo run; e.g. `1234` - default is 0xC0FFEE
- `round` skips to the Nth round for that seed
- `blue_asset_filename` can be used to give the Blue team a different ActionSet than what Red gets; 
   by default, both teams follow the same AI 'doctrine'. The `assets/arena_b.actionset` file is a 
   sample - you can edit it and pass in `arena_b.actionset` as `blue_asset_filename` to try it out, 
   but you can also create and use any other file you want for this - as long as the schema is OK.

These CLI args are primarily designed for AI development purposes, so they aren't essential unless 
you want to mess about with the demo AI logic yourself.
