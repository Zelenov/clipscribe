# Stories, markers and pauses

Issue #63. The owner explained what ranges and markers mean, and asked for pauses. This replaces
the "moments that stand out" idea behind `important` mode (#10, #20,
[important-moments-2.md](important-moments-2.md)).

## What changes

`MomentsMode::Important` (the default) now asks for:

- **Stories** (the segments, `Description::segments`): each the shortest stretch that tells a
  coherent story on its own and could be cut out and posted as a short vertical video, judged on
  the pictures and the speech. They may overlap and need not cover the clip; a story longer than
  about three minutes is cut short at a sensible point. A fast montage is one story covering it
  (its shots are markers), and a silent, still stretch inside a story does not end it. Footage
  joined from unrelated clips gives one story per clip.
- **Markers** (`Description::markers: Vec<Marker>`, new): the beats of the stories, each a point
  in time with a title and a sentence. One per scene or subject; one per distinct shot in a fast
  montage; never on a transition; placed on the frame that makes the best screenshot.
- **Pauses** (`Description::pauses: Option<Vec<Pause>>`, new): stretches with no speech and
  nothing new on screen. Measured, not asked.

`MomentsMode::Full` is unchanged: same prompt (pinned by an exact-string test), same answer, no
markers. Pauses are measured in both modes, since they do not depend on the answer.

## Rules in `parse_answer` (Important)

Kept from #20:
- merge adjacent segments with the same description;
- drop a segment covering ≥ 90 % of the clip (`WHOLE_CLIP_FRACTION`): one story that is the whole
  video says nothing the summary does not;
- drop a segment the summary already says (literal containment, ≥ 20 characters);
- read `main` (the suggested In/Out) as before.

Dropped from #20: the tiling rule and `distinct_parts`. Stories of joined clips tile the video by
design (the issue's own test), so "ranges that cover the clip collapse to the summary" would throw
away exactly the right answer. `distinct_parts` existed only to excuse tiling, so it left the
schema.

New:
- a segment that is the main range (overlap ≥ 90 % of their union) is dropped: `main` says it;
- markers: `t_s` inside the clip (a little past the end becomes the end), a title (made from the
  description when empty, as for segments), the description emptied when it is the title; sorted,
  one per 0.5 s (the first kept), at most `MAX_FRAMES`.

After the answer, in `describe_clip`, every marker moves to a frame that was sent (two landing
on one frame become one). Frames are labelled to the whole second (`t=0:04` for 4.57 s) and the
model answers with the label, so a marker at a whole second goes to the nearest frame with that
label; one with decimals (shot labels carry them) or with no frame of its label goes to the
nearest frame (review round 3: nearest-number snapping put "4" on the frame at 3.57 s). At most
20 markers (`MAX_MARKERS`, or one per frame sent), in the prompt and when reading: each costs
40–80 output tokens, and the answer must fit the 4 000 tokens of Haiku, GPT-4.1 and Flash-Lite
with the summary and up to 12 segments in any language (review round 4). The model can only judge frames it saw, so "the best
screenshot" is one of them; with `--frames shots` those are mid-shot, never in a transition.

## Pauses

`find_pauses(samples, cues, duration_s)`:

1. **No speech**: the gaps between subtitle lines, each line widened by 0.25 s on both sides
   (`SPEECH_MARGIN_S`: lines are timed by hand or by speech recognition, neither exact to the
   frame), plus before the first and after the last line.
2. **Nothing new on screen**: inside each gap, runs of decoded pictures whose 8×8 luma
   fingerprint stays within 4 grey levels (`STILL_CELL_DIFF`) of the run's first picture **in
   every cell**. Comparing with the run's first picture, not only the previous one, stops a slow
   drift from passing as still; comparing every cell, not the mean, stops slow motion in a small
   part of the frame from hiding in the average (review round 2: with a mean of 0.01 the turning
   Earth, 0–8 s of the stitched clip, came out as a pause when nobody spoke over it).
3. A pause runs from the run's first picture to its last, and is kept when at least 1.5 s long
   (`MIN_PAUSE_S`). What happens between two pictures is not known, so two neighbouring pictures
   more than 2.05 s apart (`MAX_PROBE_GAP_S`), or with a shot change between them (`--frames
   shots`), end a run: a pause is what can be cut safely.

The pictures are every candidate decoded, not only the frames sent: with key frames that is four
per frame sent (every 0.5 s on a 30 s clip), with `--frames interval` the frames sent (every 2 s),
with `--frames shots` the frames sent (mid-shot). Nothing extra is decoded, so pauses cost no time
and no tokens. The price: key frames on clips over about 8 minutes are more than 2 s apart (240 candidates at
most), and `--frames interval` over 2 minutes, so long clips find fewer pauses or none. Fewer
pauses, never wrong ones. `--frames shots` has mostly one picture per shot, so it does not look
for pauses at all (`None`): a re-run with it keeps the pauses an earlier run wrote to the file.

Measured on the test clips, the busiest cell's change from a picture 1.5 s earlier: a held frame
0–1 grey levels; the slowly turning Earth 6–10 (its mean change only 0.004, which is why the
mean is not used); the Mandelbrot zoom 50–90; a cut up to 180. Between neighbouring pictures 0.5 s
apart the Earth changes its busiest cell by 2–4, so a run on it ends within a second, shorter
than a pause. The threshold sits just above a held frame: real footage at rest with sensor noise
or exposure flicker may exceed it, which loses a pause, never invents one.

**Without subtitles, pauses are not looked for** (`None`, absent in the file, `null` in
`--json`). Without them silence cannot be told from untranscribed speech, and a talking head with
no subtitles would be one long "pause". Detecting silence from the sound is a separate idea
(issue filed, see below).

## API

- `Description` gains `markers` and `pauses`, and derives `Default`. Breaking for struct literals
  → minor version (0.19 → 0.20), in `version.md` `## Changed`.
- New `Marker {time_s, title, description}` and `Pause {start_s, end_s}` at the crate root.
  `describe_file::Marker` (the file format's marker) keeps its name in its own module.
- `schema_for(Important)` has `markers` instead of `distinct_parts`.
- `DescribeFile` gains `pauses: Option<Vec<Span>>` (breaking for struct literals).
- The cache key says `moments=stories` instead of `moments=important`, so clips described before
  are described again (once) instead of coming back without markers.

## Description file

Stories become `moments` with `end_s`, markers point `moments` (as the issue proposed); `pauses`
is a new top-level list of `{start_s, end_s}`, sorted, absent when not looked for and `[]` when
none were found. Additive: the format stays version 1. `merge_run` takes the new run's pauses,
or keeps the old ones when the new run did not look; `problems` checks they are inside the video
and sorted.

## Command line

Text: stories as before, markers indented under them by time, pauses on one line:

```
  0:00–0:12  Earth at night: The night side of the Earth turns, city lights glowing.
    0:05  City lights: Lights of Europe and Africa.
  0:12–0:20  Fractal zoom: A colourful Mandelbrot fractal zooms in.
  Pauses: 0:08–0:11
```

`--json`: `markers` (`t_s`, `title`, `description`) and `pauses` (a list, or `null` when not
looked for) on every clip.

## Cost

The answer grows by the markers: about 25 output tokens each. Measured on the stitched clip below.

## Test plan

- Unit: stories that tile the video are kept; overlapping stories kept; a story equal to main
  dropped; markers parsed, clamped, deduplicated, snapped; pauses from silence ∩ stillness, cut
  back from speech, short ones dropped, slow drift not a pause, none without subtitles; file
  mapping, merge and checks; cache round trip and old lines; CLI lines and JSON.
- Clip (Linux CI): `tests/clips/stitched.mp4` with speech around its held frame has exactly that
  one pause, with key frames and with interval sampling.
- Live (`CLIPSCRIBE_LIVE_API_KEY`, Haiku): the stitched clip's stories come back as its three
  source clips, each boundary within 2.5 s.

`tests/clips/stitched.mp4` (28 s, 480×270, no sound) is made with ffmpeg, the command in
`tests/clips.txt`: 0–8 s the rotating Earth of `file_example_MP4_480_1_5MG.mp4`, 8–12 s its last
frame held, 12–20 s ffmpeg's `mandelbrot` source, 20–28 s its `life` source. The three sample
clips in `tests/clips/` are one and the same Earth video, so they cannot be the "unrelated clips"
on their own.

## Decisions made without the owner

- **Pauses are measured, not asked.** The model sees a frame every couple of seconds and has no
  sound; subtitle gaps and fingerprints are exact, free and deterministic.
- **No subtitles → no pauses** (see above), rather than guessing silence.
- **A single kept story is not the main range.** `main` trims a lead-in/lead-out; a story is a
  postable stretch. They stay separate fields; a story that *is* the main range is dropped as a
  repeat.
- **`full` stays as it is**: chapters for editors who want the whole timeline cut up; no markers
  there, so its pinned prompt is untouched.
- **The tiling rule and `distinct_parts` are removed** (see above).
- **Markers are not required to sit inside a story.** A clip that is one story has no segments
  (the whole-video rule) but still has beats.
- **Markers snap to sent frames.** Without it a marker could sit between frames, mid-transition.
- **The three-minute cap is in the prompt only.** Cutting a story in code would cut at an
  arbitrary second, not "a sensible point".
- **Library names**: `Marker` and `Pause`, the issue's words.
- **The cache is invalidated once** for `important` runs (new key), because an old answer has no
  markers and a different meaning of ranges.

## Live check (Haiku 4.5, `tests/clips/stitched.mp4`, 14 key frames)

- Without subtitles, three runs: all three gave exactly the three source clips as stories
  (0:00–0:11, 0:12–0:19, 0:20–0:28), with one or two markers each, never on the cut. About 3 840
  input and 320 output tokens, $0.0055 a run.
- With a two-line `.srt` around the held frame ("This is our planet at night…", "And this is the
  Mandelbrot set, zooming in forever."): pauses `0:08–0:11` (8.07–11.57 s), exactly the held
  frame. The stories became two: the Earth, and the fractal and the cells together, because the
  narration calls it all the Mandelbrot set. Judging on speech as well as pictures does that; the
  live test runs without subtitles.
- Marker descriptions often restate their story's sentence in other words. Not filtered: a
  literal check would not catch it, and the title alone is what Premiere shows on the timeline.

## After review: the live test in CI

The live test failed in `ci-linux` on 4 of 9 runs: the model answered `"segments": []` and called
the joined video one "visual journey", and once it wrote times as m.ss. Linux's decoder picks
slightly different key frames (4.07, 7.07, 15.07, 24.07 s where Windows picks 4.57, 6.57, 15.57,
24.57 s). Sent locally, CI's exact frames failed 1 time in 10, and Windows' frames 0 in 10.

The prompt had an exit: "when the whole clip is one story there are no segments". It now asks for
every story, never an empty list. A clip that is one story gives that one story, and the
whole-clip rule in `parse_answer` drops it, the same rule as before, applied in code instead of
asked of the model. It also says joined clips are never one story, and that times are seconds,
never m.ss. After that: CI's frames 20 of 20, Windows' frames 10 of 10, and the single Earth clip
still has no stories (its one whole-clip story is dropped) but keeps its markers.

## Review notes not taken

- Recomputing pauses on a cache hit, or a new key for `full` mode: a hit has no pictures to
  measure, and a new key would pay to describe every cached `full` clip again for pauses alone.
  Noted in `version.md` instead.
- Sending the measured pauses to the model as text: the prompt now says a silent, still stretch
  does not end a story; sending them is a prompt change worth its own live check.
- Fingerprinting the frames of `--frames interval` once instead of twice (before and after
  turning them upright): 64 averages of a 512 px picture, next to its JPEG encoding, cost nothing
  measurable, and one code path for the probes is simpler.
- Sharing the markers/pauses JSON between the cache and `--json`: segments are written the same
  way twice today; the two formats are allowed to drift (the cache has its own version).

## Follow-ups (filed as `idea`)

- Silence from the sound track, so clips without subtitles get pauses too (#65).
- frename: pauses get their own colour on the timeline (the issue's follow-up, frename's side).
