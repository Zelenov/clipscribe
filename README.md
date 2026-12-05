# clipscribe

<img src="https://raw.githubusercontent.com/Zelenov/clipscribe/main/docs/icon/clipscribe-256.png" align="left" width="128" height="128" alt="clipscribe icon">

Describe what happens in video clips, and when, with Claude, ChatGPT or Gemini — a Rust crate
([frename](https://github.com/Zelenov/frename) uses it).

A video file and its subtitles go in; a one-sentence summary, the clip's stories, their beats as
markers, and the pauses an editor can cut come out, even for clips with no speech.

<br clear="left">

## How it works

- Frames are read with GStreamer, at most 60 per clip, 512 px on the long side, turned upright if
  the clip has a rotation tag, and encoded as JPEG in memory. Nothing is written to disk unless you ask (see *Seeing the frames*). By
  default they are **key frames** (`FrameSampling::KeyFrames`): the clip is split into as many
  equal windows as the frame budget, and the one frame kept from each is wherever the picture
  changes the most in it, so a static shot spends no more of the budget than a clip that keeps
  cutting to something new. `FrameSampling::Interval` goes back to one frame every 2 s, spread
  evenly on a longer clip. `FrameSampling::Shots` (experimental, for edited videos) reads the clip
  once to find its shots (see *Shots of an edit*) and takes one frame from the middle of every
  shot, never from a cut or a dissolve, and spends what is left of the budget on the longest and
  busiest shots: a shot whose picture keeps changing gets more frames, a still one fewer, and a
  shot that looks the same as an earlier one gets a frame of its own only from what the other
  shots leave of the budget (otherwise it shares that shot's frame). Over 60 shots, look-alike
  and then the shortest shots get none; `Description::shots_without_frame` counts the shots the
  model did not see.
  Its cost is known only after that pass, so `estimate_usage_sampled(model, duration_s,
  subtitle_bytes, sampling)` prices it at the most, 60 frames.
  Each frame is sent with the shot it is from (`shot 3 of 10, 3.6–9.7 s`), so the model can put
  the start or end of a moment on a cut; a clip of one shot is sent as before.
- The `.srt` next to the video (`clip.mp4` → `clip.srt`), if there is one, goes along, so the
  description knows what is said. Its timing also moves frames (never adds one) to pauses, line
  starts and long lines' middles; only cue times are used, so any `Cue`s work.
- One request goes to Claude (Anthropic), ChatGPT (OpenAI) or Gemini (Google); the answer is
  structured JSON, and moments outside the clip are dropped. Clips over 30 minutes are refused.
- Moments (segments) default to **stories** (`MomentsMode::Important`): each the shortest
  stretch that tells a coherent story on its own and could be posted as a short video, judged on
  the pictures and the speech. Stories may overlap; clips joined into one video come back as one
  story each; a story that is (nearly) the whole clip, or the main range, is left out.
  `MomentsMode::Full` goes back to covering the whole clip in consecutive stretches.
- **Markers** (`Description::markers`, `Marker { time_s, title, description }`) are the beats of
  the stories: one per scene or subject, one per shot of a fast montage, never on a transition,
  each on the frame sent that makes the best screenshot. `important` mode only.
- **Pauses** (`Description::pauses`, `Pause { start_s, end_s }`) are stretches with no speech and
  nothing new on screen, to cut out, measured from the subtitles and the frames already read (free;
  limits in `Pause`'s docs). `None` when the clip has no subtitles.
- A clip with a lead-in or lead-out gets a **main range** (`Description::main`, `"main"` in
  `--json`, `Main:` in the text output): the part an editor would keep, as a suggested In/Out.
  It is absent when the whole clip is usable, and never set in `full` mode.
- **Your own notes** (`Options::instructions`, at most 2000 characters) go into every request of
  `describe`, `describe_with_tags`, `suggest_tags` and `describe_moment`: names to use ("the man
  who appears most often is Eugene"), things to mark as moments ("the moon"), tags to suggest. They
  steer what is named, marked or tagged; they cannot change the answer's format or language. A
  tag they ask for that is not in your vocabulary comes back as a tag idea. `None` leaves every
  request as it was. Add their length to `subtitle_bytes` when you price a clip.

## As a library

```toml
[dependencies]
clipscribe = { version = "0.1", default-features = false, features = ["frames"] }
```

```rust
use std::sync::atomic::AtomicBool;
use clipscribe::{describe, srt, FrameSampling, MomentsMode, Options, SummaryLanguage, MODELS};

let video = std::path::Path::new("clip.mp4");
let options = Options {
    api_key: std::env::var("ANTHROPIC_API_KEY")?,
    model: MODELS[0],
    language: SummaryLanguage::English,
    frame_sampling: FrameSampling::KeyFrames,
    moments: MomentsMode::Important,
    instructions: None,
};
let subtitles = srt::load_for(video)?;
let described = describe(video, &subtitles, &options, &AtomicBool::new(false), |stage| {
    eprintln!("{stage:?}"); // Frame { done, total }, then Asking { provider }; Retrying while it waits
})?;
println!("{}", described.description.summary);
for story in &described.description.segments {
    println!("{:.0}–{:.0} s: {}", story.start_s, story.end_s, story.description);
}
for marker in &described.description.markers {
    println!("  {:.0} s: {}", marker.time_s, marker.title);
}
if let Some(pauses) = &described.description.pauses {
    // `None` when the clip has no subtitles.
    println!("{} pauses", pauses.len());
}
println!("${:.4}", options.model.cost_usd(described.usage));
```

`ass::load_for(video)` reads a `.ass` / `.ssa` next to the video the same way, as plain text.

Everything blocks: call it from a worker thread. `describe` fails with `Error::Cancelled`,
`Unreadable` (damaged or empty file), `Blank` (every frame one flat colour and no subtitles;
nothing sent), `TooLong`, `InstructionsTooLong`, `Ai(AiError)` (rejected key, no credit, limits,
network, timeout), `BadAnswer` (billed, but not usable) or `Declined { why, usage }`: the clip
shows sexual content (`Declined::Sexual`, never described), the model refused it (`Refused`) or
the provider's safety system blocked it (`Blocked`); `why.reason()` says which in words.
`Error::billed()` is what a failed clip still cost. The model is told not to guess who people
are, so famous people are not named from their faces; film clips are described like any other
footage. `estimate_usage` and `Model::cost_usd` price a clip before
sending it; `frames::clip_duration_s` reads its length.

Every entry of `MODELS` carries its `Provider` (`Anthropic`, `OpenAi` or `Gemini`);
`options.api_key` is read against whichever provider `options.model` belongs to, so switching to
a GPT or Gemini model is just picking a different `MODELS` entry and that provider's key — nothing else about the call changes.

### Tag suggestions

`describe_with_tags(video, subtitles, vocabulary, &options, ...)` describes a clip and suggests
tags from a `&[Tag]` vocabulary in one request, returning a `DescribedWithTags`. A vocabulary is a
closed list — one tag per line in a `name — hint` file, read with `parse_vocabulary` — instead of
the model inventing tags freely: each suggestion gets a confidence and, when it does not apply to
the whole clip, the time ranges where it does; a tag is never suggested outside the vocabulary,
but the model may add short, unscored `new_tag_ideas` for anything worth tagging that the
vocabulary does not cover.

`suggest_tags(description, duration_s, subtitles, vocabulary, &options, cancel)` tags a clip
already described earlier instead, from its `Description` alone — cheaper, no video read, works
without the `frames` feature — at the cost of not seeing anything the description itself left
out. `estimate_tags_usage` prices either.

### One moment

`describe_moment(video, at_s, window_s, subtitles, &options, cancel)` names and describes the
frame at `at_s`, for a marker there, instead of the whole clip: a fast, cheap, single request
reading only the frame plus `window_s` on each side of it and any subtitle lines that overlap that
same window. `MOMENT_WINDOW_S` (1 s) is a reasonable default for `window_s`. Returns a
`DescribedMoment { moment: Moment { name, description }, usage }` — `moment.name` is a few words,
fit for a marker label; `usage` prices with `Model::cost_usd` like any other call.
`describe_moment_notifying(…, on_stage)` does the same and calls `on_stage` with `Stage::Released`
once the frames are read and the video file is closed (before the request, which can take a
while), then `Stage::Asking` and `Stage::Retrying`.

### Shots of an edit

`detect_shots(video, cancel)` finds where an edited video changes picture: one pass over the clip
(it blocks while it decodes; `cancel` stops it), no request and no cost.

```rust
let shots = clipscribe::detect_shots("edit.mp4".as_ref(), &AtomicBool::new(false))?;
for shot in &shots.shots {
    println!("{:.2}–{:.2} s", shot.start_s, shot.end_s);
}
```

Each `Shot` has `start_s`, `end_s` and `enters_by` (`None` for the first, then `Cut`, `Dissolve`
or `Fade`); each `Transition` in `shots.transitions` has its `kind` and start and end (the same
for a cut). A dissolve or fade belongs to no shot: it is the gap between one shot's `end_s` and
the next one's `start_s`. Cuts are found to the frame; the start of a dissolve can come up to a
third of a second late, because the thresholds are first values, not yet tuned on many real
edits. A camera flash, a pan or a zoom is not a cut, and a shot is at least half a second. A clip
without cuts is one shot. A clip over 30 minutes is refused, as for `describe`.
`shots::find_shots` does the same on frames you decoded yourself, and works without the `frames`
feature.

### Description file

A described clip can be saved as `clip.describe.json` next to the video, in the format of
[docs/describe-format.md](docs/describe-format.md): parts or moments with marker titles (stories
with an end, markers as points), pauses, the suggested In/Out, cuts, tags, and the picture's size
and frame rate. Premiere and Resolve markers,
people's names and caption placement all read this one file.

```rust
use clipscribe::describe_file::{save_run, DescribeFile};

let path = save_run(video, &described_clip, MomentsMode::Important, "en", &cancel)?;
let file = DescribeFile::read(&path)?.expect("just written")?;
assert!(file.problems().is_empty());
```

`save_run` reads the frame size and cuts from the video (nothing more is sent) and merges with
a file already there: what a person made or changed (`"by": "user"`, the In/Out) stays, the old
run's items are replaced. `DescribeFile` parses and writes the file (keeping fields it does not
know), `problems` lists the rules a file breaks, `merge_run` merges two runs, `apply_edits`
applies an editor's marker edits (renamed, moved, added, deleted) by the format's rules,
`marker_title_and_description` gives a marker's title and its description (left out when it
only repeats the title), and
`render_mentions` shows `@p1` as the person's name. Every `Segment` now has a `title` for its
marker, and `Description::lang` says what language the text is in.

### Whole folders

`describe_folder` describes many clips in one call, several at once, and can resume a stopped
run and stop at a budget:

```rust
use clipscribe::{
    cache_path, describe_folder, find_videos, group_clips, Budget, Cache, DescribedClip,
    GroupOptions, RunOptions,
};

let videos = find_videos(&["footage".into()])?; // the videos in the folder, sorted
let cache = Cache::open(&cache_path("footage".as_ref(), None))?;
let budget = Budget::new(Some(5.0)); // US dollars
let run = describe_folder(&videos, Some(&cache), &RunOptions::default(), &options, &budget,
    &AtomicBool::new(false), |event| eprintln!("{event:?}"));
// Only the described (or cached) clips can be grouped: keep each one's index into `videos`.
let described: Vec<(usize, &DescribedClip)> = run.clips.iter().enumerate()
    .filter_map(|(i, c)| c.record().map(|r| (i, &r.clip)))
    .collect();
let grouping = group_clips(
    &described.iter().map(|(_, clip)| *clip).collect::<Vec<_>>(),
    &GroupOptions::default(), // pictures only; `words: true` is experimental
);
for ((i, _), groups) in described.iter().zip(&grouping.clips) {
    println!("{}: group {}", videos[*i].display(), groups.group);
}
```

`grouping.clips[n]` belongs to the `n`th clip passed to `group_clips`, which is not `videos[n]`
as soon as one video failed or was not started: keep the index, as above.

- **Resume.** The `Cache` is a `.clipscribe-cache.jsonl` file next to the videos (or in a
  directory you pass to `cache_path`). A clip is found by its `FileIdentity` (size, modification
  time and a hash of its first, middle and last 64 KiB) and the settings it was described with,
  so a renamed clip is still found and a different model or `.srt` describes it again. Each clip
  is written as soon as it is done: a crash or a cancel loses only the clips in work.
  `RunOptions::force` describes everything again.
- **Several at once.** `RunOptions::jobs` clips (default 4) are in flight; a rate limit on one
  pauses all of them.
- **Budget.** Before each request, `Budget` sets aside the most it can cost (the answer counted at
  its longest, so several times what it usually costs). A request that does not fit only because
  of the others in flight waits for them to settle; one that could pass the cap even alone is not
  sent, the clip comes back `ClipOutcome::OverBudget`, and no new clip is described — the clips
  left are still served from the cache when it has them (`serve_after_stop`, also for a loop over
  several folders), and `Budget::refused_usd` says what the refused clip could have cost. A
  timeout or an unreadable answer counts as its whole bound, since it may have been billed. The
  cap holds as long as each request is billed at most once and within its bound; OpenAI's image
  billing is taken from its published formulas, and a request retried after a lost connection
  may, rarely, have been billed twice.
- **Outcomes.** `FolderRun::clips` has a `ClipOutcome` per video, in order (`Described`, `Cached`,
  `Failed`, `OverBudget`, `NotStarted`), with `usage` (what this run spent) and `stopped` (why it
  stopped early, if it did). `FolderEvent`s arrive from the worker threads, for a progress display.
  A `Cached` clip's `usage` is what it cost when it was first described, not part of this run's.
- **Grouping.** `group_clips(clips, &GroupOptions::default())` puts clips, and stretches within
  them, in one `Group` when they look like the same shot, with a label taken from the
  descriptions. The pictures (8×8 brightness grids of the frames already sent, whatever the
  exposure, turned sideways too) find duplicates, re-exports, a clip stored sideways and a camera
  that did not move. It costs nothing, runs offline and gives the same groups every time; the
  threshold is provisional, measured on near-duplicates and synthetic patterns, not yet on real
  retakes. `GroupOptions { words: true }` is **experimental** and off by default: it also joins
  clips whose descriptions share many words, which finds the same subject filmed again from
  elsewhere, but can join unrelated clips described in similar everyday words ("a woman in a
  bright kitchen", "a woman in a bright office"), miss the same subject reworded, and chain
  groups together on a large folder. Its threshold was tuned on descriptions written for the
  tests, not on real ones: check the groups before relying on them.

To build your own loop instead, the parts are public: `CacheKey`, `Cache::get`/`put`,
`cached_clip`, `describe_clip` (one clip, within a `Budget`), `Budget::reserve_or_wait` and
`request_cost_bound`.
### Seeing the frames

To check which images the model got, call `set_debug_frames_dir(Some(dir))` (or set
`CLIPSCRIBE_DEBUG_FRAMES=<dir>`). `describe`, `describe_with_tags` and `describe_moment` then write
`<dir>/<video name>/`: every frame as the same JPEG bytes that were sent, named by time
(`0012.40s.jpg`), and a `frames.json` with each frame's time, how it was picked (`key_frame`,
`interval`, `shot` or `moment`; for the subtitles `pause`, `cue_start` or `long_cue`) and its
size. A setter and a variable, not an `Options` field, so nothing that builds `Options` changes.
A write error is only logged. `dump_clip_frames` (`dump_clip_frames_with_subtitles` for a clip
with subtitles) writes the frames without sending anything.

### Features

| Feature | |
|---|---|
| `cli` (default) | The `clipscribe` binary (clap, ctrlc). Implies `frames`. |
| `frames` (default) | GStreamer frame reading, `describe` and `describe_folder`. |
| none | Models, languages, request and answer types, the estimate, `srt`, `ass`, the three providers' clients, the cache and `group_clips`, with no GStreamer. |

## Building

GStreamer's runtime and development files are needed for the `frames` feature.

- **Linux:** `sudo apt-get install libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-libav`
- **Windows:** the official MSVC package from gstreamer.freedesktop.org, or
  `scripts/install-gstreamer.ps1` (what CI uses); `PKG_CONFIG_PATH` must point at its
  `lib\pkgconfig` and its `bin` must be on `PATH`.
- **macOS:** `brew install gstreamer`.

```sh
cargo build --release
cargo test    # the frame tests decode tests/clips on Linux
```

`CLIPSCRIBE_LIVE_API_KEY` makes `cargo test` send one real request (about $0.01).

## Releasing

Bump the version in `Cargo.toml` and put it as the first heading of `version.md`, with the
changes under it. A push that changes `version.md` runs `.github/workflows/release.yml`: on
`main` it publishes the crate to crates.io (the `CARGO_REGISTRY_TOKEN` secret) and a GitHub
release `vX.Y.Z` with the three builds; on any other branch, a draft release
`vX.Y.Z-<branch>` and a crates.io dry run.

## License

MIT
